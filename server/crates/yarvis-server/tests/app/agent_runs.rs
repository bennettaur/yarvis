//! Tests for agent runs: starting single and fan-out runs on Claude Code,
//! OpenCode and Pi, the startup sweep, and the routes viewers follow them on.
//!
//! The fake CLIs are shell scripts. On macOS the first exec of a freshly
//! written executable waits several seconds on a security scan, which would
//! eat into the runs' timeouts, so every fake is a symlink to one dispatcher
//! that runs `<fake>.sh` with `/bin/sh`: only the dispatcher is ever scanned.
//! The tests that record a pid read its start time with `/bin/ps`, so they
//! fail inside a sandbox that blocks it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_agent_cli::args::{ClaudePermissionMode, RUN_GUARDRAIL};
use yarvis_agent_cli::args::{RunPolicy, SECRET_HOME_PATHS, home_dir, locked_down_settings};
use yarvis_agent_cli::plugins::PluginName;
use yarvis_agent_cli::{AgentRunEvent, AgentRunFinalStatus};
use yarvis_server::app;
use yarvis_server::features::agent_runs::service::{
    ClaudeRunOptions, Combine, FanOutBackend, FanOutRunOptions, OutputSpec, PartOwn, Recheck,
    RunActivity, RunDeps, RunPart, fail_interrupted_agent_runs, get_agent_run_events,
    prune_agent_run_events_at, start_claude_fan_out_run, start_claude_run,
};

use crate::common::features::Api;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../yarvis-agent-cli/tests/fixtures"
);

/// The one executable the fakes link to. Kept between runs under a fixed
/// name, so a Mac scans it once rather than on every run.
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

/// An executable standing in for `claude` (or OpenCode, Pi, sandbox-exec)
/// that runs `body` as a shell script.
pub(crate) fn fake_claude(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(dir.join(format!("{name}.sh")), format!("{body}\n")).unwrap();
    std::os::unix::fs::symlink(&*DISPATCHER, &path).unwrap();
    path.to_string_lossy().into_owned()
}

pub(crate) fn lines(items: &[Value]) -> String {
    let mut text = items
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    text.push('\n');
    text
}

/// A fake that prints the given stream-json lines.
fn fake_printing(dir: &Path, name: &str, items: &[Value]) -> String {
    let file = dir.join(format!("{name}.jsonl"));
    std::fs::write(&file, lines(items)).unwrap();
    fake_claude(dir, name, &format!("cat \"{}\"", file.display()))
}

/// Replays a captured stream-json transcript, as the real CLI printed it.
fn replay(dir: &Path, name: &str) -> String {
    fake_claude(
        dir,
        &format!("replay-{name}"),
        &format!("cat \"{FIXTURES}/{name}\""),
    )
}

/// A `result` line, as Claude Code ends a run.
pub(crate) fn result_line(overrides: Value) -> Value {
    let mut line = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": "done",
        "total_cost_usd": 0.01,
        "duration_ms": 1000,
        "session_id": "session-1",
    });
    for (k, v) in overrides.as_object().unwrap() {
        line[k] = v.clone();
    }
    line
}

/// A temp folder by its real path, as the runs see it.
fn temp_dir(prefix: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new().prefix(prefix).tempdir().unwrap();
    let real = std::fs::canonicalize(dir.path()).unwrap();
    (dir, real)
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Count {
    count: i64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Counts {
    counts: Vec<i64>,
}

fn run_options(cwd: &Path) -> ClaudeRunOptions {
    ClaudeRunOptions {
        kind: "test-kind".into(),
        target_key: "gh:o/r/1".into(),
        cwd: text(cwd),
        prompt: "count the files".into(),
        policy: RunPolicy {
            allowed_tools: vec!["Read".into()],
            max_budget_usd: Some(1.0),
            ..Default::default()
        },
        output: None,
        finish_output: None,
        plugins: vec![],
        timeout: Duration::from_secs(10),
        meta: json!({}),
    }
}

fn deps(program: &str) -> RunDeps {
    RunDeps {
        program: Some(program.into()),
        instance: Some("test".into()),
        ..Default::default()
    }
}

/// The run's row, every column, keyed by column name.
async fn row(db: &PgPool, id: Uuid) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(r) FROM agent_runs r WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn run_count(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM agent_runs")
        .fetch_one(db)
        .await
        .unwrap()
}

async fn events(db: &PgPool, id: Uuid) -> Vec<Value> {
    get_agent_run_events(db, id)
        .await
        .unwrap()
        .map(|stored| stored.events)
        .unwrap_or_default()
}

/// Waits on `check`, failing with `what` after ten seconds.
async fn until<F, Fut>(what: &str, mut check: F)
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

fn has(log: &[Value], wanted: &Value) -> bool {
    log.iter().any(|event| {
        wanted
            .as_object()
            .unwrap()
            .iter()
            .all(|(k, v)| event.get(k) == Some(v))
    })
}

fn approx(actual: Option<f64>, expected: f64) {
    let actual = actual.expect("a cost");
    assert!(
        (actual - expected).abs() < 0.005,
        "{actual} is not about {expected}"
    );
}

mod refusing_a_run {
    use super::*;

    #[tokio::test]
    async fn refuses_a_permission_mode_that_approves_on_its_own() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        for mode in [
            ClaudePermissionMode::BypassPermissions,
            ClaudePermissionMode::Auto,
        ] {
            let mut options = run_options(&dir);
            options.policy.permission_mode = Some(mode);
            let error = start_claude_run(&api.state, options, deps("claude"))
                .await
                .err()
                .unwrap();
            assert!(error.contains("not allowed"), "{error}");
        }
        assert_eq!(run_count(api.db()).await, 0);
    }

    #[tokio::test]
    async fn refuses_a_budget_that_isnt_positive() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let mut options = run_options(&dir);
        options.policy.max_budget_usd = Some(0.0);
        let error = start_claude_run(&api.state, options, deps("claude"))
            .await
            .err()
            .unwrap();
        assert!(error.contains("maxBudgetUsd"), "{error}");
    }

    #[tokio::test]
    async fn refuses_a_directory_that_isnt_there_before_recording_anything() {
        let api = Api::new().await;
        let error = start_claude_run(
            &api.state,
            run_options(Path::new("/definitely/not/here")),
            deps("claude"),
        )
        .await
        .err()
        .unwrap();
        assert!(error.contains("no such directory"), "{error}");
        assert_eq!(run_count(api.db()).await, 0);
    }

    #[tokio::test]
    async fn refuses_an_added_directory_that_is_relative_or_missing_before_recording_anything() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        for add_dir in ["relative/dir", "/definitely/not/here"] {
            let mut options = run_options(&dir);
            options.policy.add_dirs = vec![add_dir.into()];
            let error = start_claude_run(&api.state, options, deps("claude"))
                .await
                .err()
                .unwrap();
            assert!(
                error.contains("absolute path") || error.contains("no such directory"),
                "{error}"
            );
        }
        assert_eq!(run_count(api.db()).await, 0);
    }
}

mod a_run {
    use super::*;

    #[tokio::test]
    async fn records_the_validated_structured_output_the_cost_and_a_terminal_row() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let mut options = run_options(&dir);
        options.output = Some(OutputSpec::of::<Count>());
        let handle = start_claude_run(
            &api.state,
            options,
            deps(&replay(&dir, "subagent-structured-output.jsonl")),
        )
        .await
        .unwrap();
        let id = handle.id;
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Succeeded);
        assert_eq!(outcome.output, Some(json!({ "count": 2 })));
        assert_eq!(outcome.error, None);
        let stored = row(api.db(), id).await;
        assert_eq!(stored["status"], "succeeded");
        assert_eq!(stored["result"], json!({ "count": 2 }));
        assert_eq!(stored["cost_usd"], json!(0.012149559999999998));
        assert_eq!(stored["session_id"], "e4aa03c0-b411-4d9f-9a54-fd1d3f9870af");
        assert_eq!(stored["kind"], "test-kind");
        assert_eq!(stored["target_key"], "gh:o/r/1");
        assert_eq!(stored["instance"], "test");
        let log = events(api.db(), id).await;
        assert_eq!(
            log.last(),
            Some(&json!({ "type": "done", "status": "succeeded" }))
        );
        assert!(log.iter().any(|e| e["type"] == "subagent"));
    }

    #[tokio::test]
    async fn finishes_the_answer_with_what_the_run_read_before_storing_it() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let mut options = run_options(&dir);
        options.output = Some(OutputSpec::of::<Count>());
        options.finish_output = Some(Box::new(|mut answer: Value, activity: &RunActivity| {
            answer["read"] = json!(
                activity
                    .reads
                    .iter()
                    .map(|r| r.path.clone())
                    .collect::<Vec<_>>()
            );
            Ok(answer)
        }));
        let handle = start_claude_run(
            &api.state,
            options,
            deps(&replay(&dir, "subagent-structured-output.jsonl")),
        )
        .await
        .unwrap();
        let id = handle.id;
        let expected = json!({ "count": 2, "read": ["/work/repo/a.txt"] });
        assert_eq!(handle.done.await.unwrap().output, Some(expected.clone()));
        assert_eq!(row(api.db(), id).await["result"], expected);
    }

    #[tokio::test]
    async fn fails_the_run_rather_than_storing_a_half_finished_answer_when_the_finishing_step_throws()
     {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let mut options = run_options(&dir);
        options.output = Some(OutputSpec::of::<Count>());
        options.finish_output = Some(Box::new(|_, _| Err("could not count".into())));
        let handle = start_claude_run(
            &api.state,
            options,
            deps(&replay(&dir, "subagent-structured-output.jsonl")),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert_eq!(outcome.output, None);
        assert!(outcome.error.unwrap().contains("could not count"));
    }

    #[tokio::test]
    async fn records_its_process_so_a_sweep_after_a_crash_can_find_it() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_claude(&dir, "pid", "sleep 0.3; echo '{}'");
        let handle = start_claude_run(&api.state, run_options(&dir), deps(&program))
            .await
            .unwrap();
        let id = handle.id;
        handle.done.await.unwrap();
        assert!(row(api.db(), id).await["pid"].as_i64().unwrap() > 0);
    }

    #[tokio::test]
    async fn redacts_credentials_in_the_structured_output_before_validating_and_storing_it() {
        #[derive(Serialize, Deserialize, JsonSchema)]
        struct Note {
            note: String,
        }
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_printing(
            &dir,
            "secret-output",
            &[result_line(
                json!({ "structured_output": { "note": "key sk-ant-abcdefghijklmnopqrstuvwx" } }),
            )],
        );
        let mut options = run_options(&dir);
        options.output = Some(OutputSpec::of::<Note>());
        let handle = start_claude_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let id = handle.id;
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Succeeded);
        assert!(
            !json!(outcome.output)
                .to_string()
                .contains("abcdefghijklmnop")
        );
        assert!(
            !row(api.db(), id).await["result"]
                .to_string()
                .contains("abcdefghijklmnop")
        );
    }

    #[tokio::test]
    async fn fails_with_redacted_stderr_when_the_process_exits_without_a_result() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_claude(
            &dir,
            "crash",
            "echo 'not logged in: token=ghp_abcdefghijklmnopqrstuvwx' >&2; exit 1",
        );
        let handle = start_claude_run(&api.state, run_options(&dir), deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        let error = outcome.error.unwrap();
        assert!(error.contains("not logged in"), "{error}");
        assert!(!error.contains("abcdefghijklmnop"), "{error}");
    }

    #[tokio::test]
    async fn fails_without_rejecting_when_the_program_cant_be_started() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let missing = text(&dir.join("no-such-claude"));
        let handle = start_claude_run(&api.state, run_options(&dir), deps(&missing))
            .await
            .unwrap();
        let id = handle.id;
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(
            outcome
                .error
                .unwrap()
                .contains("could not start Claude Code")
        );
        assert_eq!(row(api.db(), id).await["status"], "failed");
    }

    #[tokio::test]
    async fn fails_with_the_apis_reason_when_the_run_reports_an_error() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let handle = start_claude_run(
            &api.state,
            run_options(&dir),
            deps(&replay(&dir, "api-error.jsonl")),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(outcome.error.unwrap().starts_with("API Error:"));
    }

    #[tokio::test]
    async fn fails_when_the_run_stopped_at_a_limit_even_though_it_isnt_flagged_an_error() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_printing(
            &dir,
            "max-turns",
            &[result_line(
                json!({ "subtype": "error_max_turns", "result": "" }),
            )],
        );
        let handle = start_claude_run(&api.state, run_options(&dir), deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert_eq!(outcome.error.as_deref(), Some("error_max_turns"));
    }

    #[tokio::test]
    async fn fails_when_a_schema_was_asked_for_and_no_structured_answer_came() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_printing(&dir, "no-answer", &[result_line(json!({}))]);
        let mut options = run_options(&dir);
        options.output = Some(OutputSpec::of::<Count>());
        let handle = start_claude_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        assert_eq!(
            handle.done.await.unwrap().error.as_deref(),
            Some("the run finished without a structured answer")
        );
    }

    #[tokio::test]
    async fn fails_when_the_answer_doesnt_match_the_schema() {
        #[derive(Serialize, Deserialize, JsonSchema)]
        struct CountText {
            count: String,
        }
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let mut options = run_options(&dir);
        options.output = Some(OutputSpec::of::<CountText>());
        let handle = start_claude_run(
            &api.state,
            options,
            deps(&replay(&dir, "subagent-structured-output.jsonl")),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(
            outcome
                .error
                .unwrap()
                .contains("did not match the expected shape")
        );
    }

    #[tokio::test]
    async fn times_out_keeping_an_estimate_of_what_it_spent() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let assistant = json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "message": {
                "id": "msg_1",
                "model": "claude-opus-5-5",
                "usage": { "input_tokens": 1000, "output_tokens": 1000 },
                "content": [{ "type": "text", "text": "working" }],
            },
        });
        let program = fake_claude(&dir, "hang-usage", &format!("echo '{assistant}'; sleep 30"));
        let mut options = run_options(&dir);
        options.timeout = Duration::from_millis(300);
        let handle = start_claude_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let id = handle.id;
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(outcome.error.unwrap().contains("timed out"));
        approx(outcome.cost_usd, 0.024);
        approx(row(api.db(), id).await["cost_usd"].as_f64(), 0.024);
    }

    #[tokio::test]
    async fn reports_an_output_line_too_large_to_read() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_claude(
            &dir,
            "huge",
            "head -c 4100000 /dev/zero | tr '\\0' 'x'; echo",
        );
        let handle = start_claude_run(&api.state, run_options(&dir), deps(&program))
            .await
            .unwrap();
        assert_eq!(
            handle.done.await.unwrap().error.as_deref(),
            Some("a line of Claude Code's output was too large to read")
        );
    }

    #[tokio::test]
    async fn closes_a_delegation_left_open_by_a_cancel_as_failed() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let delegation = json!({
            "type": "assistant",
            "parent_tool_use_id": null,
            "message": {
                "id": "m",
                "content": [
                    { "type": "tool_use", "id": "t1", "name": "Agent", "input": { "subagent_type": "reviewer" } },
                ],
            },
        });
        let program = fake_claude(
            &dir,
            "delegate-hang",
            &format!("echo '{delegation}'; sleep 30"),
        );
        let handle = start_claude_run(&api.state, run_options(&dir), deps(&program))
            .await
            .unwrap();
        let id = handle.id;
        let registry = api.state.agent_runs.registry.clone();
        until("the delegation", || {
            let history = registry.history(&id.to_string());
            async move {
                history
                    .iter()
                    .any(|e| matches!(e, AgentRunEvent::Subagent { .. }))
            }
        })
        .await;
        registry.cancel(&id.to_string());
        assert_eq!(
            handle.done.await.unwrap().status,
            AgentRunFinalStatus::Cancelled
        );
        let log = events(api.db(), id).await;
        assert!(has(
            &log,
            &json!({ "type": "subagent", "phase": "stop", "id": "t1", "failed": true })
        ));
        assert_eq!(
            log.last(),
            Some(&json!({ "type": "done", "status": "cancelled" }))
        );
    }

    #[tokio::test]
    async fn hands_the_plugin_a_fresh_copy_gone_once_the_run_ends() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let args_file = dir.join("plugin-args.txt");
        // Records the plugin dir and whether its manifest is there while it runs.
        let program = fake_claude(
            &dir,
            "plugin-args",
            &format!(
                "for a in \"$@\"; do if [ \"$prev\" = \"--plugin-dir\" ]; then echo \"$a\" > \"{0}\"; ls \"$a/.claude-plugin\" >> \"{0}\"; fi; prev=\"$a\"; done",
                args_file.display()
            ),
        );
        let mut options = run_options(&dir);
        options.plugins = vec![PluginName::YarvisReview];
        let handle = start_claude_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        handle.done.await.unwrap();
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let mut recorded = recorded.trim().lines();
        let plugin_dir = recorded.next().unwrap();
        assert!(plugin_dir.ends_with("/yarvis-review"), "{plugin_dir}");
        assert_eq!(recorded.next(), Some("plugin.json"));
        assert!(!Path::new(plugin_dir).exists());
    }
}

fn counts_combine() -> Combine {
    Box::new(|answers: Vec<Value>, _| {
        Ok(json!({ "counts": answers.iter().map(|a| a["count"].clone()).collect::<Vec<_>>() }))
    })
}

fn fan_out_options(cwd: &Path, parts: Vec<RunPart>) -> FanOutRunOptions {
    FanOutRunOptions {
        kind: "test-kind".into(),
        target_key: "gh:o/r/1".into(),
        cwd: text(cwd),
        policy: RunPolicy {
            allowed_tools: vec!["Read".into()],
            ..Default::default()
        },
        parts,
        part_schema: OutputSpec::of::<Count>(),
        recheck: None,
        follow_up: None,
        last_part: None,
        combine: counts_combine(),
        output: OutputSpec::of::<Counts>(),
        finish_output: None,
        backend: FanOutBackend::ClaudeCode,
        after_answer: None,
        plugins: vec![],
        timeout: Duration::from_secs(10),
        meta: json!({}),
    }
}

fn part(word: &str) -> RunPart {
    RunPart {
        description: format!("the {word} part"),
        agent: Some(format!("test:{word}-agent")),
        prompt: format!("count the {word} files"),
        fallback: Some(json!({ "count": -1 })),
        own: None,
    }
}

fn retried(log: &[Value]) -> Vec<String> {
    log.iter()
        .filter(|e| e["type"] == "status")
        .filter_map(|e| e["message"].as_str())
        .filter(|m| m.starts_with("Retrying"))
        .map(str::to_string)
        .collect()
}

/// A fake whose answer depends on which part's prompt it was given.
fn parts_fake(dir: &Path, name: &str, cases: &[(&str, String)]) -> String {
    let branches = cases
        .iter()
        .map(|(word, body)| format!("  *\"{word}\"*) {body} ;;"))
        .collect::<Vec<_>>()
        .join("\n");
    fake_claude(
        dir,
        name,
        &format!("input=$(cat)\ncase \"$input\" in\n{branches}\nesac"),
    )
}

fn read_line(id: &str, path: &str) -> Value {
    json!({
        "type": "assistant",
        "parent_tool_use_id": null,
        "message": {
            "id": format!("msg_{id}"),
            "content": [{ "type": "tool_use", "id": id, "name": "Read", "input": { "file_path": path } }],
        },
    })
}

async fn processes(db: &PgPool, id: Uuid) -> Vec<Value> {
    row(db, id).await["processes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

mod a_fan_out_run {
    use super::*;

    #[tokio::test]
    async fn runs_each_part_as_its_own_agent_on_its_own_lane_and_combines_their_answers_in_order() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let one = dir.join("fan-one.jsonl");
        let two = dir.join("fan-two.jsonl");
        let go = dir.join("fan-go");
        let (_a, argv_dir) = temp_dir("yarvis-fan-argv-");
        std::fs::write(
            &one,
            lines(&[
                read_line("toolu_one", "/work/one.txt"),
                result_line(json!({ "structured_output": { "count": 1 }, "total_cost_usd": 0.02 })),
            ]),
        )
        .unwrap();
        std::fs::write(
            &two,
            lines(&[result_line(
                json!({ "structured_output": { "count": 2 }, "total_cost_usd": 0.03 }),
            )]),
        )
        .unwrap();
        // Each process records its argv (written aside, then moved into
        // place), then both wait for the test, and the first part answers last.
        let wait = format!(
            "printf '%s\\n' \"$@\" > \"{0}/.$$\"; mv \"{0}/.$$\" \"{0}/$$\"; while [ ! -f \"{1}\" ]; do sleep 0.02; done",
            argv_dir.display(),
            go.display()
        );
        let program = parts_fake(
            &dir,
            "fan-ok",
            &[
                (
                    "one",
                    format!("{wait}; sleep 0.2; cat \"{}\"", one.display()),
                ),
                ("two", format!("{wait}; cat \"{}\"", two.display())),
            ],
        );
        let activity: Arc<Mutex<Option<RunActivity>>> = Arc::default();
        let seen = activity.clone();
        let mut options = fan_out_options(&dir, vec![part("one"), part("two")]);
        options.finish_output = Some(Box::new(move |output, activity: &RunActivity| {
            *seen.lock().unwrap() = Some(activity.clone());
            Ok(output)
        }));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let id = handle.id;

        // While they run, both processes are on the crash sweep's list.
        until("both processes", || async {
            processes(api.db(), id).await.len() == 2
        })
        .await;
        let pids: std::collections::HashSet<i64> = processes(api.db(), id)
            .await
            .iter()
            .map(|p| p["pid"].as_i64().unwrap())
            .collect();
        assert_eq!(pids.len(), 2);
        // Every process gets the locked-down argv, its own agent and the part's schema.
        until("both argvs", || async {
            std::fs::read_dir(&argv_dir)
                .unwrap()
                .filter(|e| {
                    !e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with('.')
                })
                .count()
                == 2
        })
        .await;
        let mut agents = Vec::new();
        for entry in std::fs::read_dir(&argv_dir).unwrap() {
            let argv: Vec<String> = std::fs::read_to_string(entry.unwrap().path())
                .unwrap()
                .split('\n')
                .map(str::to_string)
                .collect();
            let after = |flag: &str| argv[argv.iter().position(|a| a == flag).unwrap() + 1].clone();
            assert_eq!(after("--setting-sources"), "");
            assert_eq!(
                serde_json::from_str::<Value>(&after("--settings")).unwrap(),
                locked_down_settings(&home_dir())
            );
            assert_eq!(after("--permission-mode"), "dontAsk");
            assert_eq!(
                serde_json::from_str::<Value>(&after("--json-schema")).unwrap(),
                serde_json::from_str::<Value>(OutputSpec::of::<Count>().json_schema()).unwrap()
            );
            agents.push(after("--agent"));
        }
        agents.sort();
        assert_eq!(agents, ["test:one-agent", "test:two-agent"]);
        std::fs::write(&go, "").unwrap();

        let outcome = handle.done.await.unwrap();
        // In parts order, though the first part finished last.
        assert_eq!(outcome.status, AgentRunFinalStatus::Succeeded);
        assert_eq!(outcome.output, Some(json!({ "counts": [1, 2] })));
        approx(outcome.cost_usd, 0.05);
        let activity = activity.lock().unwrap().clone().unwrap();
        assert_eq!(
            activity
                .reads
                .iter()
                .map(|r| (r.path.clone(), r.subagent_id.clone()))
                .collect::<Vec<_>>(),
            [("/work/one.txt".to_string(), Some("part-1".to_string()))]
        );
        assert_eq!(
            activity.subagents.get("part-1").map(String::as_str),
            Some("test:one-agent")
        );

        let log = events(api.db(), id).await;
        assert!(log.contains(&json!({
            "type": "subagent",
            "phase": "start",
            "id": "part-2",
            "name": "test:two-agent",
            "description": "the two part",
        })));
        for lane in ["part-1", "part-2"] {
            assert!(has(
                &log,
                &json!({ "type": "subagent", "phase": "stop", "id": lane, "failed": false })
            ));
        }
        assert!(has(
            &log,
            &json!({ "type": "tool", "name": "Read", "subagentId": "part-1" })
        ));
        assert_eq!(
            log.last(),
            Some(&json!({ "type": "done", "status": "succeeded" }))
        );
        // Once a process exits it leaves the list, so the sweep can't kill a reused pid.
        until("the list to empty", || async {
            processes(api.db(), id).await.is_empty()
        })
        .await;
    }

    #[derive(Serialize, Deserialize, JsonSchema)]
    struct Named {
        name: String,
    }

    /// Fakes for parts "one" and "two" and a last one, each recording its working folder and argv.
    fn recording_parts(dir: &Path) -> String {
        let answer = |word: &str, structured: Value| {
            let file = dir.join(format!("last-{word}.jsonl"));
            std::fs::write(
                &file,
                lines(&[result_line(json!({ "structured_output": structured }))]),
            )
            .unwrap();
            let record = dir.join(format!("last-{word}.args"));
            let run = format!(
                "{{ pwd -P; printf '%s\\n' \"$@\"; }} > \"{}\"; cat \"{}\"",
                record.display(),
                file.display()
            );
            (word.to_string(), run)
        };
        let cases = [
            answer("one", json!({ "name": "a" })),
            answer("two", json!({ "count": 2 })),
            answer("final", json!({ "count": 3 })),
        ];
        let cases: Vec<(&str, String)> =
            cases.iter().map(|(w, r)| (w.as_str(), r.clone())).collect();
        parts_fake(dir, "fan-last", &cases)
    }

    #[tokio::test]
    async fn runs_a_last_part_on_the_others_answers_and_holds_a_part_to_its_own_folder_and_schema()
    {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let (_o, own_dir) = temp_dir("yarvis-agent-runs-own-");
        let (_e, extra) = temp_dir("yarvis-agent-runs-extra-");
        let program = recording_parts(&dir);
        let mut own = part("one");
        own.own = Some(PartOwn {
            cwd: text(&own_dir),
            add_dirs: vec![text(&extra)],
            answer: OutputSpec::of::<Named>(),
        });
        let mut options = fan_out_options(&dir, vec![own, part("two")]);
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let given = seen.clone();
        options.last_part = Some(Box::new(move |answers, fell_back| {
            assert_eq!(fell_back, [false, false]);
            *given.lock().unwrap() = answers.to_vec();
            Ok(part("final"))
        }));
        options.combine =
            Box::new(|answers, _| Ok(json!({ "counts": [answers.len(), answers[2]["count"]] })));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.output,
            Some(json!({ "counts": [3, 3] })),
            "{outcome:?}"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            [json!({ "name": "a" }), json!({ "count": 2 })]
        );

        let record = |word: &str| -> Vec<String> {
            let text = std::fs::read_to_string(dir.join(format!("last-{word}.args"))).unwrap();
            text.lines().map(str::to_string).collect()
        };
        let real = |dir: &Path| text(&std::fs::canonicalize(dir).unwrap());
        let one = record("one");
        assert_eq!(one[0], real(&own_dir));
        assert!(one.contains(&"--restricted".to_string()));
        assert!(one.contains(&text(&extra)));
        assert!(
            one.iter()
                .any(|a| a == OutputSpec::of::<Named>().json_schema())
        );
        for word in ["two", "final"] {
            let shared = record(word);
            assert_eq!(shared[0], real(&dir));
            assert!(!shared.contains(&"--restricted".to_string()));
            assert!(
                shared
                    .iter()
                    .any(|a| a == OutputSpec::of::<Count>().json_schema())
            );
        }
    }

    #[tokio::test]
    async fn fails_when_the_last_part_cant_be_made_and_never_makes_it_once_a_part_has_failed() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = recording_parts(&dir);
        let mut options = fan_out_options(&dir, vec![part("two")]);
        options.last_part = Some(Box::new(|_, _| Err("nowhere to write".into())));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(outcome.error.unwrap().contains("nowhere to write"));

        // "one" answers with a name where the run wants a count.
        let mut needed = part("one");
        needed.fallback = None;
        let mut options = fan_out_options(&dir, vec![needed, part("two")]);
        options.last_part = Some(Box::new(|_, _| Ok(part("final"))));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(!dir.join("last-final.args").exists());
    }

    #[tokio::test]
    async fn runs_a_last_part_though_every_other_fell_back() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = recording_parts(&dir);
        // "one" answers with a name where the run wants a count.
        let mut options = fan_out_options(&dir, vec![part("one")]);
        options.last_part = Some(Box::new(|_, fell_back| {
            assert_eq!(fell_back, [true]);
            Ok(part("final"))
        }));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.output,
            Some(json!({ "counts": [-1, 3] })),
            "{outcome:?}"
        );
    }

    /// What [`followed_up`] saw.
    struct FollowedUp {
        output: Value,
        /// The paths read so far, each time the follow-up was asked.
        asked: Vec<Vec<String>>,
        fell_back: Vec<bool>,
        /// The reads behind the answers that were kept.
        answered: Vec<String>,
    }

    /// A part that answers 1, and passes named "again" that run `again`.
    async fn followed_up(again: String) -> FollowedUp {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let first = dir.join("fan-first.jsonl");
        std::fs::write(
            &first,
            lines(&[
                read_line("toolu_one", "/work/one.txt"),
                result_line(json!({ "structured_output": { "count": 1 } })),
            ]),
        )
        .unwrap();
        let program = parts_fake(
            &dir,
            "fan-follow",
            &[
                ("again", again),
                ("first", format!("cat \"{}\"", first.display())),
            ],
        );
        let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let fell_back: Arc<Mutex<Vec<bool>>> = Arc::default();
        let (seen, flags) = (asked.clone(), fell_back.clone());
        let mut options = fan_out_options(&dir, vec![part("first")]);
        options.follow_up = Some(Arc::new(move |index, pass, reads| {
            assert_eq!((index, pass), (0, seen.lock().unwrap().len()));
            seen.lock()
                .unwrap()
                .push(reads.iter().map(|r| r.path.clone()).collect());
            Some(part("again"))
        }));
        options.combine = Box::new(move |answers, fell_back| {
            *flags.lock().unwrap() = fell_back;
            counts_combine()(answers, vec![])
        });
        let answered: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = answered.clone();
        options.finish_output = Some(Box::new(move |report, activity| {
            let paths = activity.answered_reads.iter().map(|r| r.path.clone());
            *kept.lock().unwrap() = paths.collect();
            Ok(report)
        }));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.status,
            AgentRunFinalStatus::Succeeded,
            "{outcome:?}"
        );
        FollowedUp {
            output: outcome.output.unwrap(),
            asked: asked.lock().unwrap().clone(),
            fell_back: fell_back.lock().unwrap().clone(),
            answered: answered.lock().unwrap().clone(),
        }
    }

    #[tokio::test]
    async fn runs_the_passes_a_follow_up_asks_for_twice_at_most_and_combines_their_answers() {
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let again = dir.join("fan-again.jsonl");
        std::fs::write(
            &again,
            lines(&[
                read_line("toolu_two", "/work/two.txt"),
                result_line(json!({ "structured_output": { "count": 2 } })),
            ]),
        )
        .unwrap();
        let run = followed_up(format!("cat \"{}\"", again.display())).await;
        assert_eq!(run.output, json!({ "counts": [1, 2, 2] }));
        // Each pass is asked about with every read so far.
        assert_eq!(
            run.asked,
            [
                vec!["/work/one.txt"],
                vec!["/work/one.txt", "/work/two.txt"]
            ]
        );
        assert_eq!(run.fell_back, [false, false, false]);
    }

    #[tokio::test]
    async fn keeps_a_parts_answer_when_its_follow_up_fails_and_not_what_the_failed_pass_read() {
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let read = dir.join("fan-read.jsonl");
        std::fs::write(&read, lines(&[read_line("toolu_two", "/work/two.txt")])).unwrap();
        let run = followed_up(format!("cat \"{}\"; exit 1", read.display())).await;
        assert_eq!(run.output, json!({ "counts": [1] }));
        assert_eq!(run.asked.len(), 1);
        assert_eq!(run.answered, ["/work/one.txt"]);
    }

    #[tokio::test]
    async fn stops_a_slow_follow_up_in_time_to_keep_the_parts_answer() {
        let run = followed_up("sleep 60".into()).await;
        assert_eq!(run.output, json!({ "counts": [1] }));
        assert_eq!(run.asked.len(), 1);
    }

    #[tokio::test]
    async fn follows_up_each_part_on_its_own_reads_and_not_one_that_failed() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let answer = |word: &str| {
            let file = dir.join(format!("fan-{word}.jsonl"));
            let path = format!("/work/{word}.txt");
            std::fs::write(
                &file,
                lines(&[
                    read_line(&format!("toolu_{word}"), &path),
                    result_line(json!({ "structured_output": { "count": 1 } })),
                ]),
            )
            .unwrap();
            format!("cat \"{}\"", file.display())
        };
        let program = parts_fake(
            &dir,
            "fan-lanes",
            &[
                ("left", answer("left")),
                ("broken", "exit 1".into()),
                ("right", answer("right")),
            ],
        );
        /// A part's index, and the paths it had read when asked about.
        type Asked = (usize, Vec<String>);
        let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
        let seen = asked.clone();
        let parts = vec![part("left"), part("broken"), part("right")];
        let mut options = fan_out_options(&dir, parts);
        options.follow_up = Some(Arc::new(move |index, _, reads| {
            let paths = reads.iter().map(|r| r.path.clone()).collect();
            seen.lock().unwrap().push((index, paths));
            None
        }));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.output, Some(json!({ "counts": [1, -1, 1] })));
        let mut asked = asked.lock().unwrap().clone();
        asked.sort();
        let own = |i: usize, path: &str| (i, vec![path.to_string()]);
        assert_eq!(asked, [own(0, "/work/left.txt"), own(2, "/work/right.txt")]);
    }

    /// What a run of one part comes to when its answer 1 is sent back with the
    /// note "recheck", which runs `again`, and which answers reached `settle`.
    async fn rechecked(first: &str, again: String) -> (Value, Vec<(Value, Value)>, Vec<String>) {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = parts_fake(
            &dir,
            "fan-recheck",
            &[("recheck", again), ("first", first.into())],
        );
        let settled: Arc<Mutex<Vec<(Value, Value)>>> = Arc::default();
        let answered: Arc<Mutex<Vec<String>>> = Arc::default();
        let (seen, kept) = (settled.clone(), answered.clone());
        let mut options = fan_out_options(&dir, vec![part("first")]);
        options.recheck = Some(Recheck {
            ask: Arc::new(|answer: &Value| {
                (answer["count"] == 1).then(|| "recheck the count".to_string())
            }),
            settle: Arc::new(move |first: Value, second: Value| {
                seen.lock().unwrap().push((first, second.clone()));
                second
            }),
        });
        options.finish_output = Some(Box::new(move |report, activity| {
            let paths = activity.answered_reads.iter().map(|r| r.path.clone());
            *kept.lock().unwrap() = paths.collect();
            Ok(report)
        }));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        let settled = settled.lock().unwrap().clone();
        let answered = answered.lock().unwrap().clone();
        (outcome.output.unwrap(), settled, answered)
    }

    /// Shell printing an answer of `count` after reading `path`.
    fn answering(count: i64, path: &str) -> String {
        let result = result_line(json!({ "structured_output": { "count": count } }));
        format!(
            "printf '%s\\n' '{}' '{result}'",
            read_line(&format!("toolu_{count}"), path)
        )
    }

    #[tokio::test]
    async fn sends_an_answer_back_once_with_what_is_wrong_and_settles_the_two() {
        let first = answering(1, "/work/one.txt");
        // Answers 1 again, which would be sent back were there no limit.
        let (output, settled, answered) = rechecked(&first, answering(1, "/work/two.txt")).await;
        assert_eq!(output, json!({ "counts": [1] }));
        assert_eq!(settled, [(json!({ "count": 1 }), json!({ "count": 1 }))]);
        // What it opened to put the answer right doesn't count as reviewed.
        assert_eq!(answered, ["/work/one.txt"]);
        let (output, ..) = rechecked(&first, answering(5, "/work/two.txt")).await;
        assert_eq!(output, json!({ "counts": [5] }));
        // One that holds up is left alone.
        let (output, settled, _) = rechecked(&answering(3, "/work/one.txt"), "exit 1".into()).await;
        assert_eq!((output, settled.len()), (json!({ "counts": [3] }), 0));
    }

    #[tokio::test]
    async fn doesnt_send_back_an_answer_that_took_a_second_try_to_fit() {
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let tried = dir.join("tried");
        // Fails the first time and answers 1, which would be sent back, the second.
        let first = format!(
            "if [ -e '{0}' ]; then {1}; else touch '{0}'; exit 1; fi",
            tried.display(),
            answering(1, "/work/one.txt")
        );
        let (output, settled, _) = rechecked(&first, answering(5, "/work/two.txt")).await;
        assert_eq!((output, settled.len()), (json!({ "counts": [1] }), 0));
    }

    #[tokio::test]
    async fn sends_back_a_follow_up_passs_answer_too() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = parts_fake(
            &dir,
            "fan-recheck-follow",
            &[
                ("recheck", answering(5, "/work/three.txt")),
                ("again", answering(1, "/work/two.txt")),
                ("first", answering(3, "/work/one.txt")),
            ],
        );
        let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let seen = asked.clone();
        let mut options = fan_out_options(&dir, vec![part("first")]);
        options.follow_up = Some(Arc::new(move |_, pass, reads| {
            seen.lock()
                .unwrap()
                .push(reads.iter().map(|r| r.path.clone()).collect());
            (pass == 0).then(|| part("again"))
        }));
        options.recheck = Some(Recheck {
            ask: Arc::new(|answer: &Value| (answer["count"] == 1).then(|| "recheck it".into())),
            settle: Arc::new(|_, second| second),
        });
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.output, Some(json!({ "counts": [3, 5] })));
        assert_eq!(
            asked.lock().unwrap()[1],
            ["/work/one.txt", "/work/two.txt"],
            "the read made to put it right isn't counted"
        );
    }

    #[tokio::test]
    async fn keeps_the_first_answer_when_the_second_fails_or_takes_too_long() {
        for again in ["exit 1", "sleep 60"] {
            let first = answering(1, "/work/one.txt");
            let (output, settled, _) = rechecked(&first, again.into()).await;
            assert_eq!(output, json!({ "counts": [1] }), "{again}");
            assert!(settled.is_empty());
        }
    }

    #[tokio::test]
    async fn asks_a_part_again_once_when_its_answer_doesnt_fit_and_falls_back_after_a_second_failure()
     {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let tried = dir.join("fan-flaky-tried");
        let bad = dir.join("fan-bad.jsonl");
        let good = dir.join("fan-good.jsonl");
        std::fs::write(
            &bad,
            lines(&[result_line(
                json!({ "structured_output": { "count": "many" } }),
            )]),
        )
        .unwrap();
        std::fs::write(
            &good,
            lines(&[result_line(json!({ "structured_output": { "count": 3 } }))]),
        )
        .unwrap();
        let program = parts_fake(
            &dir,
            "fan-retry",
            &[
                (
                    "flaky",
                    format!(
                        "if [ -f \"{0}\" ]; then cat \"{1}\"; else touch \"{0}\"; cat \"{2}\"; fi",
                        tried.display(),
                        good.display(),
                        bad.display()
                    ),
                ),
                ("broken", "echo \"broken part\" >&2; exit 1".into()),
            ],
        );
        let fell_back: Arc<Mutex<Vec<bool>>> = Arc::default();
        let flags = fell_back.clone();
        let mut broken = part("broken");
        broken.fallback = Some(json!({ "count": 100 }));
        let mut options = fan_out_options(&dir, vec![part("flaky"), broken]);
        options.combine = Box::new(move |answers, fell_back| {
            *flags.lock().unwrap() = fell_back;
            counts_combine()(answers, vec![])
        });
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let id = handle.id;
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Succeeded);
        assert_eq!(outcome.output, Some(json!({ "counts": [3, 100] })));
        assert_eq!(*fell_back.lock().unwrap(), [false, true]);
        let log = events(api.db(), id).await;
        // The parts run at once, so either may retry first.
        let mut retries = retried(&log);
        retries.sort();
        assert_eq!(retries.len(), 2, "{retries:?}");
        assert!(
            retries[0].contains("Retrying the broken part: Claude Code exited with code 1"),
            "{retries:?}"
        );
        assert!(
            retries[1].contains("Retrying the flaky part: its answer did not match"),
            "{retries:?}"
        );
        assert!(has(
            &log,
            &json!({ "type": "subagent", "phase": "stop", "id": "part-1", "failed": false })
        ));
        assert!(has(
            &log,
            &json!({ "type": "subagent", "phase": "stop", "id": "part-2", "failed": true })
        ));
    }

    #[tokio::test]
    async fn fails_the_run_when_every_part_fails_rather_than_answering_only_fallbacks() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_claude(
            &dir,
            "fan-all-fail",
            "cat > /dev/null; echo \"no key\" >&2; exit 1",
        );
        let handle = start_claude_fan_out_run(
            &api.state,
            fan_out_options(&dir, vec![part("one"), part("two")]),
            deps(&program),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert_eq!(outcome.output, None);
        let error = outcome.error.unwrap();
        assert!(error.contains("every part of the run failed"), "{error}");
        assert!(error.contains("no key"), "{error}");
    }

    #[tokio::test]
    async fn fails_when_a_part_with_no_fallback_fails_twice_though_another_answered() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let answer = dir.join("fan-only-one.jsonl");
        std::fs::write(
            &answer,
            lines(&[result_line(json!({ "structured_output": { "count": 1 } }))]),
        )
        .unwrap();
        let program = parts_fake(
            &dir,
            "fan-no-fallback",
            &[
                ("one", format!("cat \"{}\"", answer.display())),
                ("two", "echo \"two broke\" >&2; exit 1".into()),
            ],
        );
        let mut two = part("two");
        two.fallback = None;
        let handle = start_claude_fan_out_run(
            &api.state,
            fan_out_options(&dir, vec![part("one"), two]),
            deps(&program),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(outcome.error.unwrap().contains("the two part failed"));
    }

    #[tokio::test]
    async fn fails_keeping_what_the_parts_cost_when_the_combined_answer_doesnt_fit_the_runs_schema()
    {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_printing(
            &dir,
            "fan-one-part",
            &[result_line(
                json!({ "structured_output": { "count": 1 }, "total_cost_usd": 0.04 }),
            )],
        );
        let mut options = fan_out_options(&dir, vec![part("one")]);
        options.combine = Box::new(|_, _| Ok(json!({ "counts": "one" })));
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(
            outcome
                .error
                .unwrap()
                .contains("did not match the expected shape")
        );
        approx(outcome.cost_usd, 0.04);

        let mut throwing = fan_out_options(&dir, vec![part("one")]);
        throwing.combine = Box::new(|_, _| Err("bad merge".into()));
        let handle = start_claude_fan_out_run(&api.state, throwing, deps(&program))
            .await
            .unwrap();
        let thrown = handle.done.await.unwrap();
        assert!(thrown.error.unwrap().contains("bad merge"));
        approx(thrown.cost_usd, 0.04);
    }

    #[tokio::test]
    async fn fails_the_run_and_its_row_when_an_answer_hook_panics() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_printing(
            &dir,
            "fan-panicking-hook",
            &[result_line(json!({ "structured_output": { "count": 1 } }))],
        );
        let mut in_combine = fan_out_options(&dir, vec![part("one")]);
        in_combine.combine = Box::new(|_, _| panic!("combine blew up"));
        let mut in_finish = fan_out_options(&dir, vec![part("one")]);
        in_finish.finish_output = Some(Box::new(|_, _| panic!("finish blew up")));
        let mut in_after = fan_out_options(&dir, vec![part("one")]);
        in_after.after_answer = Some(Box::new(|_, _| Box::pin(async { panic!("after blew up") })));

        for (options, message) in [
            (in_combine, "combine blew up"),
            (in_finish, "finish blew up"),
            (in_after, "after blew up"),
        ] {
            let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
                .await
                .unwrap();
            let outcome = handle.done.await.unwrap();
            assert_eq!(outcome.status, AgentRunFinalStatus::Failed, "{message}");
            let error = outcome.error.unwrap();
            assert!(
                error.contains("panicked") && error.contains(message),
                "{error}"
            );
            let (status,): (String,) =
                sqlx::query_as("SELECT status FROM agent_runs WHERE id = $1")
                    .bind(handle.id)
                    .fetch_one(api.db())
                    .await
                    .unwrap();
            assert_eq!(status, "failed", "{message}");
        }
    }

    #[tokio::test]
    async fn stops_every_part_on_a_cancel_without_retrying_any() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let program = fake_claude(&dir, "fan-slow", "cat > /dev/null; sleep 5");
        let started = Instant::now();
        let handle = start_claude_fan_out_run(
            &api.state,
            fan_out_options(&dir, vec![part("one"), part("two")]),
            deps(&program),
        )
        .await
        .unwrap();
        let id = handle.id;
        until("both processes", || async {
            processes(api.db(), id).await.len() == 2
        })
        .await;
        api.state.agent_runs.registry.cancel(&id.to_string());
        assert_eq!(
            handle.done.await.unwrap().status,
            AgentRunFinalStatus::Cancelled
        );
        // Killed, not left to finish their sleep.
        assert!(started.elapsed() < Duration::from_secs(4));
        let log = events(api.db(), id).await;
        assert!(retried(&log).is_empty());
        for lane in ["part-1", "part-2"] {
            assert!(has(
                &log,
                &json!({ "type": "subagent", "phase": "stop", "id": lane, "failed": true })
            ));
        }
    }

    #[tokio::test]
    async fn cancels_a_part_still_waiting_for_a_slot_without_starting_it_and_gives_the_slot_back() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let started = dir.join("fan-started");
        let program = fake_claude(
            &dir,
            "fan-waiting",
            &format!(
                "cat > /dev/null; echo x >> \"{}\"; sleep 5",
                started.display()
            ),
        );
        let slots = Arc::new(Semaphore::new(1));
        let handle = start_claude_fan_out_run(
            &api.state,
            fan_out_options(&dir, vec![part("one"), part("two")]),
            RunDeps {
                slots: Some(slots.clone()),
                ..deps(&program)
            },
        )
        .await
        .unwrap();
        let id = handle.id;
        until("the first process", || async { started.exists() }).await;
        api.state.agent_runs.registry.cancel(&id.to_string());
        assert_eq!(
            handle.done.await.unwrap().status,
            AgentRunFinalStatus::Cancelled
        );
        assert_eq!(std::fs::read_to_string(&started).unwrap(), "x\n");
        let log = events(api.db(), id).await;
        assert!(has(
            &log,
            &json!({ "type": "subagent", "phase": "stop", "id": "part-2", "failed": true })
        ));
        assert!(slots.try_acquire().is_ok());
    }

    #[tokio::test]
    async fn fails_the_whole_run_at_its_deadline_stopping_every_part_retrying_none() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let quick = dir.join("fan-quick.jsonl");
        std::fs::write(
            &quick,
            lines(&[result_line(json!({ "structured_output": { "count": 1 } }))]),
        )
        .unwrap();
        let program = parts_fake(
            &dir,
            "fan-deadline",
            &[
                ("one", format!("cat \"{}\"", quick.display())),
                ("two", "sleep 5".into()),
            ],
        );
        let started = Instant::now();
        let mut options = fan_out_options(&dir, vec![part("one"), part("two")]);
        options.timeout = Duration::from_millis(600);
        let handle = start_claude_fan_out_run(&api.state, options, deps(&program))
            .await
            .unwrap();
        let id = handle.id;
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        assert!(outcome.error.unwrap().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(4));
        let log = events(api.db(), id).await;
        assert!(retried(&log).is_empty());
        assert!(has(
            &log,
            &json!({ "type": "subagent", "phase": "stop", "id": "part-2", "failed": true })
        ));
    }

    #[tokio::test]
    async fn waits_for_a_free_slot_so_the_processes_of_every_run_together_stay_under_the_limit() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let lock = dir.join("fan-lock");
        let overlap = dir.join("fan-overlap");
        let answer = dir.join("fan-slot.jsonl");
        std::fs::write(
            &answer,
            lines(&[result_line(json!({ "structured_output": { "count": 1 } }))]),
        )
        .unwrap();
        // mkdir is atomic: a second process inside the slot at once can't miss the first.
        let program = fake_claude(
            &dir,
            "fan-slot",
            &format!(
                "cat > /dev/null\nmkdir \"{0}\" 2>/dev/null || touch \"{1}\"\nsleep 0.1; rmdir \"{0}\" 2>/dev/null\ncat \"{2}\"",
                lock.display(),
                overlap.display(),
                answer.display()
            ),
        );
        let slots = Arc::new(Semaphore::new(1));
        let mut runs = Vec::new();
        for _ in 0..2 {
            runs.push(
                start_claude_fan_out_run(
                    &api.state,
                    fan_out_options(&dir, vec![part("one"), part("two")]),
                    RunDeps {
                        slots: Some(slots.clone()),
                        ..deps(&program)
                    },
                )
                .await
                .unwrap(),
            );
        }
        for handle in runs {
            let outcome = handle.done.await.unwrap();
            assert_eq!(outcome.status, AgentRunFinalStatus::Succeeded);
            assert_eq!(outcome.output, Some(json!({ "counts": [1, 1] })));
        }
        assert!(!overlap.exists());
    }

    #[tokio::test]
    async fn refuses_a_run_with_no_parts_before_recording_anything() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-runs-");
        let error =
            start_claude_fan_out_run(&api.state, fan_out_options(&dir, vec![]), deps("claude"))
                .await
                .err()
                .unwrap();
        assert!(error.contains("at least one part"), "{error}");
        assert_eq!(run_count(api.db()).await, 0);
    }
}

/// `env` output as a map.
fn env_map(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Lines a fake writes that record what it was started with: argv, working
/// directory, environment and, for OpenCode, its config.
fn recording_lines(record: &Path) -> Vec<String> {
    vec![
        "for last in \"$@\"; do :; done".into(),
        format!("out=\"{}/$$\"", record.display()),
        "mkdir -p \"$out\"".into(),
        "printf '%s\\n' \"$@\" > \"$out/argv\"".into(),
        "pwd > \"$out/cwd\"".into(),
        "env > \"$out/env\"".into(),
    ]
}

/// Stands in for sandbox-exec, which Linux doesn't have: drops `-p <profile>`,
/// recording the profile under its pid, which the exec keeps for the CLI.
fn fake_sandbox_exec(dir: &Path, profiles: &Path) -> String {
    fake_claude(
        dir,
        "sandbox",
        &format!(
            "printf '%s' \"$2\" > \"{}/$$\"\nshift 2\nexec \"$@\"",
            profiles.display()
        ),
    )
}

/// The OpenCode and Pi runs' private folders are named by prefix in the temp
/// folder, and one test checks none is left behind, so they run one at a time.
static SANDBOXED: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Sandboxed {
    _dirs: Vec<tempfile::TempDir>,
    dir: PathBuf,
    checkout: PathBuf,
    context: PathBuf,
    profiles: PathBuf,
    sandbox_exec: String,
}

fn sandboxed() -> Sandboxed {
    let (a, dir) = temp_dir("yarvis-agent-runs-");
    let (b, checkout) = temp_dir("yarvis-sb-checkout-");
    let (c, context) = temp_dir("yarvis-sb-context-");
    let (d, profiles) = temp_dir("yarvis-sb-profiles-");
    let sandbox_exec = fake_sandbox_exec(&dir, &profiles);
    Sandboxed {
        _dirs: vec![a, b, c, d],
        dir,
        checkout,
        context,
        profiles,
        sandbox_exec,
    }
}

impl Sandboxed {
    fn options(
        &self,
        backend: FanOutBackend,
        model: &str,
        parts: Vec<RunPart>,
    ) -> FanOutRunOptions {
        let mut options = fan_out_options(&self.checkout, parts);
        options.backend = backend;
        options.policy.add_dirs = vec![text(&self.context)];
        options.policy.allowed_tools = vec!["Read".into(), "Grep".into(), "Glob".into()];
        options.policy.model = Some(model.into());
        options
    }

    fn deps(&self, program: &str, env: &[(&str, &str)]) -> RunDeps {
        RunDeps {
            program: Some(program.into()),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            instance: Some("test".into()),
            sandbox_exec: Some(self.sandbox_exec.clone()),
            ..Default::default()
        }
    }

    fn profile(&self, pid: &str) -> String {
        std::fs::read_to_string(self.profiles.join(pid)).unwrap()
    }
}

fn review_part(agent: &str, word: &str) -> RunPart {
    RunPart {
        description: format!("the {word} part"),
        agent: Some(format!("yarvis-review:{agent}")),
        prompt: format!("count the {word} files"),
        fallback: Some(json!({ "count": -1 })),
        own: None,
    }
}

/// The folder a recorded process ran in, minus its `project` subfolder.
fn root_of(record: &Path, pid: &str) -> String {
    let cwd = std::fs::read_to_string(record.join(pid).join("cwd")).unwrap();
    cwd.trim().trim_end_matches("/project").to_string()
}

fn pids(record: &Path) -> Vec<String> {
    std::fs::read_dir(record)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

mod a_fan_out_run_on_opencode {
    use super::*;

    const MODEL: &str = "anthropic/claude-sonnet-5-5";

    fn answer(sb: &Sandboxed, text: &str) -> String {
        let checkout = sb.checkout.display();
        lines(&[
            json!({
                "type": "tool_use",
                "part": {
                    "id": "prt_1",
                    "tool": "read",
                    "state": {
                        "status": "completed",
                        "input": { "path": format!("{checkout}/a.ts") },
                        "output": format!("Read file {checkout}/a.ts, lines 1-10"),
                    },
                },
            }),
            json!({ "type": "step_finish", "part": { "reason": "tool-calls", "cost": 0.01 } }),
            json!({ "type": "text", "part": { "text": text } }),
            json!({ "type": "step_finish", "part": { "reason": "stop", "cost": 0.02 } }),
        ])
    }

    fn oc_deps(sb: &Sandboxed, program: &str, env: &[(&str, &str)]) -> RunDeps {
        let catalog = sb.dir.join("oc-catalog.json");
        std::fs::write(&catalog, "{}").unwrap();
        RunDeps {
            catalog: Some(Some(catalog)),
            ..sb.deps(program, env)
        }
    }

    /// A fake `opencode` that records what it was started with, then prints
    /// the answer for the part its message names.
    fn fake_open_code(
        sb: &Sandboxed,
        name: &str,
        record: &Path,
        cases: &[(&str, String)],
    ) -> String {
        let mut script = recording_lines(record);
        script.push("cp opencode.json \"$out/config.json\"".into());
        script.push("case \"$last\" in".into());
        script.extend(
            cases
                .iter()
                .map(|(word, body)| format!("  *\"{word}\"*) {body} ;;")),
        );
        script.push("esac".into());
        fake_claude(&sb.dir, name, &script.join("\n"))
    }

    #[tokio::test]
    async fn runs_each_part_as_the_agents_prompt_in_an_opencode_config_of_its_own_and_parses_its_last_message()
     {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let (_r, record) = temp_dir("yarvis-oc-record-");
        let one = sb.dir.join("oc-one.jsonl");
        let two = sb.dir.join("oc-two.jsonl");
        std::fs::write(&one, answer(&sb, r#"{"count": 1}"#)).unwrap();
        // Fenced despite being told not to: still read.
        std::fs::write(&two, answer(&sb, "```json\n{\"count\": 2}\n```")).unwrap();
        let program = fake_open_code(
            &sb,
            "oc-ok",
            &record,
            &[
                ("one", format!("cat \"{}\"", one.display())),
                ("two", format!("cat \"{}\"", two.display())),
            ],
        );
        let activity: Arc<Mutex<Option<RunActivity>>> = Arc::default();
        let seen = activity.clone();
        let mut options = sb.options(
            FanOutBackend::OpenCode,
            MODEL,
            vec![
                review_part("risk-reviewer", "one"),
                review_part("test-reviewer", "two"),
            ],
        );
        options.finish_output = Some(Box::new(move |output, activity: &RunActivity| {
            *seen.lock().unwrap() = Some(activity.clone());
            Ok(output)
        }));
        // A harness pointing OpenCode at the user's own data folder doesn't get its way.
        let handle = start_claude_fan_out_run(
            &api.state,
            options,
            oc_deps(
                &sb,
                &program,
                &[
                    ("XDG_DATA_HOME", "/Users/someone/.local/share"),
                    ("PROVIDER_KEY", "sk-test"),
                ],
            ),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.status,
            AgentRunFinalStatus::Succeeded,
            "{outcome:?}"
        );
        assert_eq!(outcome.output, Some(json!({ "counts": [1, 2] })));
        approx(outcome.cost_usd, 0.06);
        let reads = activity.lock().unwrap().clone().unwrap().reads;
        assert_eq!(reads.len(), 2);
        for read in &reads {
            assert_eq!(read.path, format!("{}/a.ts", sb.checkout.display()));
            assert_eq!(read.offset, Some(1.0));
            assert_eq!(read.limit, Some(10.0));
        }

        let recorded = pids(&record);
        assert_eq!(recorded.len(), 2);
        let mut roots = Vec::new();
        let mut agent_ids = Vec::new();
        for pid in &recorded {
            let read = |file: &str| std::fs::read_to_string(record.join(pid).join(file)).unwrap();
            let argv: Vec<String> = read("argv")
                .trim()
                .split('\n')
                .map(str::to_string)
                .collect();
            let env = env_map(&read("env"));
            let config: Value = serde_json::from_str(&read("config.json")).unwrap();
            assert_eq!(
                argv[..7],
                [
                    "run",
                    "--standalone",
                    "--format",
                    "json",
                    "--agent",
                    argv[5].as_str(),
                    "--model"
                ]
            );
            assert_eq!(argv[7], MODEL);
            // Every folder OpenCode uses is the process's own, its working directory included.
            let root = root_of(&record, pid);
            assert!(root.contains("yarvis-opencode-"), "{root}");
            assert_eq!(env["XDG_DATA_HOME"], format!("{root}/data"));
            assert_eq!(env["XDG_CONFIG_HOME"], format!("{root}/config"));
            assert_eq!(env["OPENCODE_MODELS_PATH"], format!("{root}/models.json"));
            assert_eq!(env["OPENCODE_DISABLE_MODELS_FETCH"], "true");
            assert_eq!(env["PROVIDER_KEY"], "sk-test");
            let agent = &config["agents"][argv[5].as_str()];
            let checkout = sb.checkout.display();
            let context = sb.context.display();
            assert_eq!(
                agent["permissions"],
                json!([
                    { "action": "*", "resource": "*", "effect": "deny" },
                    { "action": "read", "resource": "*", "effect": "allow" },
                    { "action": "grep", "resource": "*", "effect": "allow" },
                    { "action": "glob", "resource": "*", "effect": "allow" },
                    { "action": "external_directory", "resource": format!("{checkout}/*"), "effect": "allow" },
                    { "action": "external_directory", "resource": format!("{context}/*"), "effect": "allow" },
                ])
            );
            let system = agent["system"].as_str().unwrap();
            assert!(system.starts_with(RUN_GUARDRAIL));
            assert!(system.contains(&format!("The PR checkout is at {checkout}.")));
            assert!(system.contains(OutputSpec::of::<Count>().json_schema()));
            // Each process ran under a profile for its own folder.
            let profile = sb.profile(pid);
            assert!(profile.contains(&format!("(allow file-write* (subpath \"{root}\")")));
            assert!(profile.contains(&format!("(subpath \"{checkout}\")")));
            assert!(profile.contains(&format!("(subpath \"{context}\")")));
            assert!(profile.contains(&format!("/{}\")", SECRET_HOME_PATHS[0])));
            assert!(profile.contains("(deny process-exec)"));
            assert!(profile.contains(&format!("(allow process-exec (literal \"{program}\")")));
            roots.push(root);
            agent_ids.push(argv[5].clone());
        }
        assert!(roots.iter().all(|root| !Path::new(root).exists()));
        agent_ids.sort();
        assert_eq!(agent_ids, ["risk-reviewer", "test-reviewer"]);
    }

    #[tokio::test]
    async fn asks_a_part_again_when_its_last_message_isnt_the_json_asked_for() {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let (_r, record) = temp_dir("yarvis-oc-record-");
        let tried = sb.dir.join("oc-tried");
        let prose = sb.dir.join("oc-prose.jsonl");
        let good = sb.dir.join("oc-good.jsonl");
        std::fs::write(&prose, answer(&sb, "I counted three files.")).unwrap();
        std::fs::write(&good, answer(&sb, r#"{"count": 3}"#)).unwrap();
        let program = fake_open_code(
            &sb,
            "oc-retry",
            &record,
            &[(
                "flaky",
                format!(
                    "if [ -f \"{0}\" ]; then cat \"{1}\"; else touch \"{0}\"; cat \"{2}\"; fi",
                    tried.display(),
                    good.display(),
                    prose.display()
                ),
            )],
        );
        let handle = start_claude_fan_out_run(
            &api.state,
            sb.options(
                FanOutBackend::OpenCode,
                MODEL,
                vec![review_part("risk-reviewer", "flaky")],
            ),
            oc_deps(&sb, &program, &[]),
        )
        .await
        .unwrap();
        let id = handle.id;
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.status,
            AgentRunFinalStatus::Succeeded,
            "{outcome:?}"
        );
        assert_eq!(outcome.output, Some(json!({ "counts": [3] })));
        let log = events(api.db(), id).await;
        assert!(
            retried(&log)
                .iter()
                .any(|m| m
                    .contains("Retrying the flaky part: it finished without a structured answer")),
            "{log:?}"
        );
    }

    #[tokio::test]
    async fn fails_a_part_with_opencodes_own_error() {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let program = fake_claude(
            &sb.dir,
            "oc-error",
            &format!("cat \"{FIXTURES}/opencode-error.jsonl\"; exit 1"),
        );
        let handle = start_claude_fan_out_run(
            &api.state,
            sb.options(
                FanOutBackend::OpenCode,
                MODEL,
                vec![review_part("risk-reviewer", "one")],
            ),
            oc_deps(&sb, &program, &[]),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(outcome.status, AgentRunFinalStatus::Failed);
        let error = outcome.error.unwrap();
        assert!(
            error.contains("Model unavailable: nonexistent-provider/nonexistent-model"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn removes_a_processs_folder_when_the_run_is_cancelled() {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let (_r, record) = temp_dir("yarvis-oc-record-");
        let program = fake_open_code(&sb, "oc-hang", &record, &[("one", "sleep 30".into())]);
        let handle = start_claude_fan_out_run(
            &api.state,
            sb.options(
                FanOutBackend::OpenCode,
                MODEL,
                vec![review_part("risk-reviewer", "one")],
            ),
            oc_deps(&sb, &program, &[]),
        )
        .await
        .unwrap();
        let id = handle.id;
        until("the process's folder", || async {
            pids(&record)
                .first()
                .is_some_and(|pid| record.join(pid).join("cwd").exists())
        })
        .await;
        // `pwd > cwd` may not have written yet; wait for its content.
        until("its working directory", || async {
            std::fs::read_to_string(record.join(&pids(&record)[0]).join("cwd"))
                .is_ok_and(|text| !text.trim().is_empty())
        })
        .await;
        let root = root_of(&record, &pids(&record)[0]);
        assert!(Path::new(&root).exists());
        api.state.agent_runs.registry.cancel(&id.to_string());
        assert_eq!(
            handle.done.await.unwrap().status,
            AgentRunFinalStatus::Cancelled
        );
        assert!(!Path::new(&root).exists());
    }

    fn opencode_folders() -> std::collections::HashSet<String> {
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("yarvis-opencode-"))
            .collect()
    }

    #[tokio::test]
    async fn fails_a_part_it_cant_set_up_frees_its_slot_for_the_rest_and_leaves_no_folder() {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let (_r, record) = temp_dir("yarvis-oc-record-");
        let answered = sb.dir.join("oc-answered.jsonl");
        std::fs::write(&answered, answer(&sb, r#"{"count": 5}"#)).unwrap();
        let program = fake_open_code(
            &sb,
            "oc-one-good",
            &record,
            &[("good", format!("cat \"{}\"", answered.display()))],
        );
        let before = opencode_folders();
        // One slot: had the failed part kept it, the other could never start.
        let handle = start_claude_fan_out_run(
            &api.state,
            sb.options(
                FanOutBackend::OpenCode,
                MODEL,
                vec![
                    review_part("no-such-agent", "bad"),
                    review_part("risk-reviewer", "good"),
                ],
            ),
            RunDeps {
                slots: Some(Arc::new(Semaphore::new(1))),
                ..oc_deps(&sb, &program, &[])
            },
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.status,
            AgentRunFinalStatus::Succeeded,
            "{outcome:?}"
        );
        assert_eq!(outcome.output, Some(json!({ "counts": [-1, 5] })));
        let left: Vec<String> = opencode_folders().difference(&before).cloned().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[tokio::test]
    async fn refuses_a_run_it_cant_set_up_before_writing_anything() {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let parts = || vec![review_part("risk-reviewer", "one")];
        let options = || sb.options(FanOutBackend::OpenCode, MODEL, parts());
        let program = fake_claude(&sb.dir, "oc-never", "exit 1");
        let refused = |options, deps| async {
            start_claude_fan_out_run(&api.state, options, deps)
                .await
                .err()
                .unwrap()
        };

        let no_program = RunDeps {
            program: None,
            ..oc_deps(&sb, &program, &[])
        };
        assert!(
            refused(options(), no_program)
                .await
                .contains("needs the harness's program")
        );
        let mut sonnet = options();
        sonnet.policy.model = Some("sonnet".into());
        assert!(
            refused(sonnet, oc_deps(&sb, &program, &[]))
                .await
                .contains("provider/model")
        );
        let mut bash = options();
        bash.policy.allowed_tools = vec!["Read".into(), "Bash".into()];
        assert!(
            refused(bash, oc_deps(&sb, &program, &[]))
                .await
                .contains("can't be given Bash")
        );
        let no_sandbox = RunDeps {
            sandbox_exec: Some(text(&sb.dir.join("no-such-sandbox"))),
            ..oc_deps(&sb, &program, &[])
        };
        assert!(
            refused(options(), no_sandbox)
                .await
                .contains("sandbox-exec")
        );
        assert!(
            refused(options(), oc_deps(&sb, "bin/opencode", &[]))
                .await
                .contains("must be a name or an absolute path")
        );
        assert!(
            refused(options(), oc_deps(&sb, "no-such-opencode-here", &[]))
                .await
                .contains("on PATH")
        );
        assert_eq!(run_count(api.db()).await, 0);
    }
}

mod a_fan_out_run_on_pi {
    use super::*;

    const MODEL: &str = "anthropic/claude-sonnet-5-5:high";

    fn answer(sb: &Sandboxed, count: i64) -> String {
        lines(&[
            json!({ "type": "session", "id": format!("s-{count}") }),
            json!({
                "type": "tool_execution_start",
                "toolCallId": "c1",
                "toolName": "read",
                "args": { "path": format!("{}/a.ts", sb.checkout.display()), "offset": 1, "limit": 10 },
            }),
            json!({
                "type": "tool_execution_end",
                "toolCallId": "c1",
                "toolName": "read",
                "result": {},
                "isError": false,
            }),
            json!({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": json!({ "count": count }).to_string() }],
                    "stopReason": "stop",
                    "usage": { "cost": { "total": 0.02 } },
                },
            }),
            json!({ "type": "agent_settled", "aborted": false }),
        ])
    }

    #[tokio::test]
    async fn runs_each_part_as_pi_with_the_agents_prompt_as_its_system_prompt_loading_nothing_else()
    {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let (_r, record) = temp_dir("yarvis-pi-record-");
        let one = sb.dir.join("pi-one.jsonl");
        let two = sb.dir.join("pi-two.jsonl");
        std::fs::write(&one, answer(&sb, 1)).unwrap();
        std::fs::write(&two, answer(&sb, 2)).unwrap();
        // A shell script, so it runs as it is rather than under Node.
        let mut script = recording_lines(&record);
        script.extend([
            "prev=\"\"; for a in \"$@\"; do [ \"$prev\" = \"--system-prompt\" ] && cp \"$a\" \"$out/system\"; prev=\"$a\"; done".to_string(),
            "case \"$last\" in".into(),
            format!("  *one*) cat \"{}\" ;;", one.display()),
            format!("  *two*) cat \"{}\" ;;", two.display()),
            "esac".into(),
        ]);
        let program = fake_claude(&sb.dir, "pi-ok", &script.join("\n"));
        // A harness pointing Pi at the user's own config folder doesn't get its way.
        let handle = start_claude_fan_out_run(
            &api.state,
            sb.options(
                FanOutBackend::Pi,
                MODEL,
                vec![
                    review_part("risk-reviewer", "one"),
                    review_part("test-reviewer", "two"),
                ],
            ),
            sb.deps(
                &program,
                &[
                    ("PI_CODING_AGENT_DIR", "/Users/someone/.pi/agent"),
                    ("PROVIDER_KEY", "sk-test"),
                ],
            ),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.status,
            AgentRunFinalStatus::Succeeded,
            "{outcome:?}"
        );
        assert_eq!(outcome.output, Some(json!({ "counts": [1, 2] })));
        approx(outcome.cost_usd, 0.04);

        let recorded = pids(&record);
        assert_eq!(recorded.len(), 2);
        for pid in &recorded {
            let read = |file: &str| std::fs::read_to_string(record.join(pid).join(file)).unwrap();
            let argv: Vec<String> = read("argv")
                .trim()
                .split('\n')
                .map(str::to_string)
                .collect();
            let env = env_map(&read("env"));
            let root = root_of(&record, pid);
            assert!(root.contains("yarvis-pi-"), "{root}");
            assert_eq!(env["HOME"], format!("{root}/home"));
            assert_eq!(env["PI_CODING_AGENT_DIR"], format!("{root}/agent"));
            assert_eq!(env["PI_OFFLINE"], "1");
            assert_eq!(env["PROVIDER_KEY"], "sk-test");
            for flag in [
                "--mode",
                "--no-session",
                "--no-extensions",
                "--no-context-files",
            ] {
                assert!(argv.iter().any(|a| a == flag), "{flag}");
            }
            let after = |flag: &str| argv[argv.iter().position(|a| a == flag).unwrap() + 1].clone();
            assert_eq!(after("--model"), MODEL);
            assert!(after("--tools").split(',').any(|t| t == "read"));
            let system = read("system");
            assert!(system.starts_with(RUN_GUARDRAIL));
            assert!(system.contains(&format!("The PR checkout is at {}.", sb.checkout.display())));
            assert!(system.contains(OutputSpec::of::<Count>().json_schema()));
            let profile = sb.profile(pid);
            assert!(profile.contains(&format!("(allow file-write* (subpath \"{root}\")")));
            assert!(profile.contains(&format!("(subpath \"{}\")", sb.checkout.display())));
            assert!(profile.contains(&format!("(allow process-exec (literal \"{program}\")")));
            // Its folder went when it exited.
            assert!(!Path::new(&root).exists());
        }
    }

    /// Found by absolute path rather than as a bare `pi` on PATH: the test
    /// can't change PATH for the run without changing it for every test in
    /// the binary. Looking a bare name up is covered by the service's unit
    /// tests.
    #[tokio::test]
    async fn finds_pi_and_lets_its_profile_run_node_and_read_pis_package() {
        let Some(node) = yarvis_agent_cli::claude_cli::on_path("node") else {
            return;
        };
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        // An npm-shaped install: bin/pi links to the package's script, with bin/node beside it.
        let (_i, install) = temp_dir("yarvis-pi-install-");
        let pkg = install.join("lib/node_modules/pi-coding-agent");
        std::fs::create_dir_all(pkg.join("dist")).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            json!({ "bin": { "pi": "dist/cli.js" } }).to_string(),
        )
        .unwrap();
        let script = pkg.join("dist/cli.js");
        std::fs::write(
            &script,
            format!(
                "#!/usr/bin/env node\nprocess.stdout.write({});\n",
                Value::String(answer(&sb, 7))
            ),
        )
        .unwrap();
        std::fs::create_dir(install.join("bin")).unwrap();
        std::os::unix::fs::symlink(&script, install.join("bin/pi")).unwrap();
        std::os::unix::fs::symlink(&node, install.join("bin/node")).unwrap();
        let handle = start_claude_fan_out_run(
            &api.state,
            sb.options(
                FanOutBackend::Pi,
                MODEL,
                vec![review_part("risk-reviewer", "one")],
            ),
            sb.deps(&text(&install.join("bin/pi")), &[]),
        )
        .await
        .unwrap();
        let outcome = handle.done.await.unwrap();
        assert_eq!(
            outcome.status,
            AgentRunFinalStatus::Succeeded,
            "{outcome:?}"
        );
        assert_eq!(outcome.output, Some(json!({ "counts": [7] })));
        let profile = pids(&sb.profiles)
            .iter()
            .map(|pid| sb.profile(pid))
            .find(|text| text.contains(&*pkg.to_string_lossy()))
            .unwrap();
        let real_node = std::fs::canonicalize(&node).unwrap();
        assert!(profile.contains(&format!("(literal \"{}\")", real_node.display())));
        assert!(profile.contains(&format!("(subpath \"{}\")", pkg.display())));
        assert!(profile.contains(&format!("(subpath \"{}\")", sb.context.display())));
    }

    #[tokio::test]
    async fn refuses_a_run_it_cant_set_up_before_writing_anything() {
        let _one_at_a_time = SANDBOXED.lock().await;
        let api = Api::new().await;
        let sb = sandboxed();
        let program = fake_claude(&sb.dir, "pi-never", "exit 1");
        let options = || {
            sb.options(
                FanOutBackend::Pi,
                MODEL,
                vec![review_part("risk-reviewer", "one")],
            )
        };
        let mut sonnet = options();
        sonnet.policy.model = Some("sonnet".into());
        let error = start_claude_fan_out_run(&api.state, sonnet, sb.deps(&program, &[]))
            .await
            .err()
            .unwrap();
        assert!(
            error.contains("a Pi run needs its model as provider/model"),
            "{error}"
        );
        let mut bash = options();
        bash.policy.allowed_tools = vec!["Read".into(), "Bash".into()];
        let error = start_claude_fan_out_run(&api.state, bash, sb.deps(&program, &[]))
            .await
            .err()
            .unwrap();
        assert!(error.contains("can't be given Bash"), "{error}");
        assert_eq!(run_count(api.db()).await, 0);
    }
}

mod process_slots {
    use tokio_util::sync::CancellationToken;

    use super::*;

    /// The slots are a tokio semaphore; this pins the two properties the runs
    /// rely on. Releasing twice can't happen: a permit is released by being dropped.
    #[tokio::test]
    async fn hands_a_freed_slot_to_the_longest_waiter_and_none_to_one_whose_wait_was_cancelled() {
        let slots = Arc::new(Semaphore::new(1));
        let first = slots.clone().acquire_owned().await.unwrap();
        let gave_up = CancellationToken::new();
        let order: Arc<Mutex<Vec<&str>>> = Arc::default();
        let cancelled = tokio::spawn({
            let (slots, gave_up, order) = (slots.clone(), gave_up.clone(), order.clone());
            async move {
                tokio::select! {
                    permit = slots.acquire_owned() => {
                        order.lock().unwrap().push("cancelled got one");
                        permit.ok()
                    }
                    _ = gave_up.cancelled() => {
                        order.lock().unwrap().push("cancelled");
                        None
                    }
                }
            }
        });
        tokio::task::yield_now().await;
        let waiting = tokio::spawn({
            let (slots, order) = (slots.clone(), order.clone());
            async move {
                let permit = slots.acquire_owned().await.unwrap();
                order.lock().unwrap().push("waiter");
                permit
            }
        });
        tokio::task::yield_now().await;
        gave_up.cancel();
        assert!(cancelled.await.unwrap().is_none());
        drop(first);
        let second = waiting.await.unwrap();
        assert_eq!(*order.lock().unwrap(), ["cancelled", "waiter"]);
        drop(second);
        let _third = slots.clone().acquire_owned().await.unwrap();
        assert!(slots.try_acquire().is_err());
    }
}

/// A process group leader the sweep was asked to kill: its pid and recorded start time.
type Leader = (i32, Option<String>);

mod after_a_restart {
    use super::*;

    #[tokio::test]
    async fn fails_this_instances_leftover_runs_kills_what_they_left_and_leaves_the_rest() {
        let api = Api::new().await;
        let db = api.db();
        let before = chrono::Utc::now() - chrono::Duration::seconds(60);
        let insert = |instance: &str, status: &str| {
            sqlx::query(
                "INSERT INTO agent_runs (kind, target_key, status, instance) VALUES ('k', 't', $1, $2) RETURNING id",
            )
            .bind(status.to_string())
            .bind(instance.to_string())
        };
        sqlx::query(
            "INSERT INTO agent_runs (kind, target_key, status, instance, started_at, pid, pid_started_at)
             VALUES ('k', 't', 'running', 'main', $1, 4242, 'then')",
        )
        .bind(before)
        .execute(db)
        .await
        .unwrap();
        // A fan-out run: every process it started leads a group of its own.
        sqlx::query(
            "INSERT INTO agent_runs (kind, target_key, status, instance, started_at, processes)
             VALUES ('k', 't', 'running', 'main', $1, $2)",
        )
        .bind(before)
        .bind(json!([{ "pid": 5151, "startedAt": "earlier" }, { "pid": 5252, "startedAt": null }]))
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_runs (kind, target_key, status, instance, started_at)
             VALUES ('k', 't', 'running', 'other', $1), ('k', 't', 'succeeded', 'main', $1)",
        )
        .bind(before)
        .execute(db)
        .await
        .unwrap();
        insert("main", "running").execute(db).await.unwrap();

        let killed: Arc<Mutex<Vec<Leader>>> = Arc::default();
        let seen = killed.clone();
        let failed = fail_interrupted_agent_runs(
            db,
            "main",
            chrono::Utc::now() - chrono::Duration::seconds(1),
            Arc::new(move |pid, started| {
                seen.lock().unwrap().push((pid, started));
                Box::pin(async { true })
            }),
        )
        .await
        .unwrap();
        assert_eq!(failed, 2);
        let mut killed = killed.lock().unwrap().clone();
        killed.sort();
        assert_eq!(
            killed,
            [
                (4242, Some("then".to_string())),
                (5151, Some("earlier".to_string())),
                (5252, None),
            ]
        );
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT status, instance FROM agent_runs")
            .fetch_all(db)
            .await
            .unwrap();
        let failed: Vec<&str> = rows
            .iter()
            .filter(|(status, _)| status == "failed")
            .map(|(_, instance)| instance.as_str())
            .collect();
        assert_eq!(failed, ["main", "main"]);
        assert_eq!(rows.iter().filter(|(s, _)| s == "running").count(), 2);
    }

    #[tokio::test]
    async fn drops_the_text_of_runs_finished_over_a_month_ago_and_nothing_else() {
        let api = Api::new().await;
        let db = api.db();
        let log = json!([
            { "type": "status", "message": "s" },
            { "type": "text", "text": "long transcript", "subagentId": null },
            { "type": "done", "status": "succeeded" },
        ]);
        let old = chrono::Utc::now() - chrono::Duration::days(40);
        sqlx::query(
            "INSERT INTO agent_runs (kind, target_key, status, instance, events, finished_at)
             VALUES ('k', 'old', 'succeeded', 'm', $1, $2), ('k', 'new', 'succeeded', 'm', $1, now())",
        )
        .bind(&log)
        .bind(old)
        .execute(db)
        .await
        .unwrap();
        assert_eq!(
            prune_agent_run_events_at(db, chrono::Utc::now())
                .await
                .unwrap(),
            1
        );
        let rows: HashMap<String, Value> =
            sqlx::query_as::<_, (String, Value)>("SELECT target_key, events FROM agent_runs")
                .fetch_all(db)
                .await
                .unwrap()
                .into_iter()
                .collect();
        assert_eq!(rows["old"], json!([log[0], log[2]]));
        assert_eq!(rows["new"], log);
    }
}

/// A request to the app as clients send it, its body left as a stream.
async fn raw_request(api: &Api, method: &str, path: &str) -> axum::response::Response {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/sidecar{path}"))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {}", api.token))
        .body(Body::empty())
        .unwrap();
    app(api.state.clone()).oneshot(request).await.unwrap()
}

/// Reads an SSE response to the end and returns its parsed frames.
async fn read_events(response: axum::response::Response) -> Vec<Value> {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes)
        .split("\n\n")
        .filter_map(|frame| frame.lines().find(|line| line.starts_with("data:")))
        .map(|line| serde_json::from_str(line["data:".len()..].trim()).unwrap())
        .collect()
}

/// A fake that streams the fixture only once the returned gate file exists.
fn gated_replay(dir: &Path, name: &str) -> (String, PathBuf) {
    let gate = dir.join(format!("{name}.release"));
    let program = fake_claude(
        dir,
        name,
        &format!(
            "echo '{{\"type\":\"system\",\"subtype\":\"init\",\"model\":\"m\"}}'\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\ncat \"{FIXTURES}/subagent-structured-output.jsonl\"",
            gate.display()
        ),
    );
    (program, gate)
}

async fn start(api: &Api, dir: &Path, program: &str) -> Uuid {
    start_claude_run(&api.state, run_options(dir), deps(program))
        .await
        .unwrap()
        .id
}

async fn finished(api: &Api, dir: &Path, program: &str, target: &str) -> Uuid {
    let mut options = run_options(dir);
    options.target_key = target.into();
    let handle = start_claude_run(&api.state, options, deps(program))
        .await
        .unwrap();
    let id = handle.id;
    handle.done.await.unwrap();
    id
}

mod following_a_run {
    use super::*;

    #[tokio::test]
    async fn streams_a_live_run_as_it_happens_ending_with_done() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-run-routes-");
        let (program, gate) = gated_replay(&dir, "live");
        let id = start(&api, &dir, &program).await;
        let response = raw_request(&api, "GET", &format!("/api/agent-runs/{id}/events")).await;
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .contains("text/event-stream")
        );

        // Read the stream as it arrives: the init status shows up while the
        // fake is still blocked, which only a live stream can deliver.
        let mut body = response.into_body();
        let mut seen = String::new();
        while !seen.contains("Claude Code started") {
            let frame = body
                .frame()
                .await
                .expect("the stream ended before the run did")
                .unwrap();
            if let Some(data) = frame.data_ref() {
                seen.push_str(&String::from_utf8_lossy(data));
            }
        }
        assert!(!seen.contains(r#""type":"done""#));
        assert_eq!(
            api.get(&format!("/api/agent-runs/{id}")).await.1["live"],
            true
        );

        std::fs::write(&gate, "").unwrap();
        while let Some(frame) = body.frame().await {
            if let Some(data) = frame.unwrap().data_ref() {
                seen.push_str(&String::from_utf8_lossy(data));
            }
        }
        assert!(seen.contains(r#""type":"result""#));
        assert!(
            seen.trim()
                .ends_with(r#"{"type":"done","status":"succeeded"}"#),
            "{seen}"
        );
    }

    #[tokio::test]
    async fn finds_the_row_terminal_by_the_time_a_viewer_sees_done() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-run-routes-");
        let (program, gate) = gated_replay(&dir, "terminal");
        let id = start(&api, &dir, &program).await;
        let response = raw_request(&api, "GET", &format!("/api/agent-runs/{id}/events")).await;
        std::fs::write(&gate, "").unwrap();
        let streamed = read_events(response).await;
        assert_eq!(
            streamed.last(),
            Some(&json!({ "type": "done", "status": "succeeded" }))
        );
        let (_, run) = api.get(&format!("/api/agent-runs/{id}")).await;
        assert_eq!(run["status"], "succeeded");
        assert_eq!(run["live"], false);
    }

    #[tokio::test]
    async fn replays_a_finished_runs_stored_events() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-run-routes-");
        let program = replay(&dir, "subagent-structured-output.jsonl");
        let id = finished(&api, &dir, &program, "gh:o/r/1").await;
        let streamed =
            read_events(raw_request(&api, "GET", &format!("/api/agent-runs/{id}/events")).await)
                .await;
        assert_eq!(
            streamed[0],
            json!({ "type": "status", "message": "Starting Claude Code" })
        );
        assert_eq!(
            streamed.last(),
            Some(&json!({ "type": "done", "status": "succeeded" }))
        );
    }

    #[tokio::test]
    async fn says_so_when_the_run_belongs_to_another_instance() {
        let api = Api::new().await;
        let log = json!([{ "type": "status", "message": "Starting Claude Code" }]);
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO agent_runs (kind, target_key, status, instance, events)
             VALUES ('k', 't', 'running', 'other', $1) RETURNING id",
        )
        .bind(&log)
        .fetch_one(api.db())
        .await
        .unwrap();
        let streamed =
            read_events(raw_request(&api, "GET", &format!("/api/agent-runs/{id}/events")).await)
                .await;
        assert_eq!(streamed[0], log[0]);
        let last = streamed.last().unwrap();
        assert_eq!(last["type"], "error");
        assert!(last.to_string().contains("another Yarvis instance"));
    }
}

mod cancelling_a_run {
    use super::*;

    #[tokio::test]
    async fn cancels_a_live_run_and_has_nothing_to_cancel_afterwards() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-run-routes-");
        let program = fake_claude(&dir, "hang", "sleep 30");
        let handle = start_claude_run(&api.state, run_options(&dir), deps(&program))
            .await
            .unwrap();
        let id = handle.id;
        let (status, _) = api
            .call("POST", &format!("/api/agent-runs/{id}/cancel"), None)
            .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(
            handle.done.await.unwrap().status,
            AgentRunFinalStatus::Cancelled
        );
        let (status, body) = api
            .call("POST", &format!("/api/agent-runs/{id}/cancel"), None)
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body["error"].as_str().unwrap().contains("already finished"));
    }

    #[tokio::test]
    async fn cant_cancel_another_instances_run() {
        let api = Api::new().await;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO agent_runs (kind, target_key, status, instance)
             VALUES ('k', 't', 'running', 'other') RETURNING id",
        )
        .fetch_one(api.db())
        .await
        .unwrap();
        let (status, body) = api
            .call("POST", &format!("/api/agent-runs/{id}/cancel"), None)
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("another Yarvis instance")
        );
    }
}

mod reading_runs {
    use super::*;

    #[tokio::test]
    async fn reads_one_run_without_its_event_log_and_lists_the_latest_by_kind_and_target() {
        let api = Api::new().await;
        let (_d, dir) = temp_dir("yarvis-agent-run-routes-");
        let program = replay(&dir, "subagent-structured-output.jsonl");
        let first = finished(&api, &dir, &program, "gh:o/r/1").await;
        finished(&api, &dir, &program, "gh:o/r/2").await;

        let (_, body) = api.get(&format!("/api/agent-runs/{first}")).await;
        assert_eq!(body["id"], first.to_string());
        assert_eq!(body["status"], "succeeded");
        assert_eq!(body["live"], false);
        assert!(body.get("events").is_none());
        assert!(body.get("pid").is_none());

        let (_, runs) = api
            .get("/api/agent-runs?kind=test-kind&target=gh:o/r/1")
            .await;
        let runs = runs.as_array().unwrap();
        assert_eq!(
            runs.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
            [json!(first.to_string())]
        );
        assert!(runs[0].get("events").is_none());
    }

    #[tokio::test]
    async fn answers_404_for_an_unknown_run_and_400_for_a_malformed_id_or_query() {
        let api = Api::new().await;
        let missing = "00000000-0000-4000-8000-000000000000";
        assert_eq!(
            api.get(&format!("/api/agent-runs/{missing}")).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api.get(&format!("/api/agent-runs/{missing}/events"))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api.call("POST", &format!("/api/agent-runs/{missing}/cancel"), None)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            api.get("/api/agent-runs/nope").await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            api.get("/api/agent-runs/nope/events").await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            api.get("/api/agent-runs?limit=0").await.0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn answers_503_without_a_database() {
        let api = Api::without_db().await;
        assert_eq!(
            api.get("/api/agent-runs").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn is_mounted_in_the_app_behind_the_bearer_token() {
        let api = Api::new().await;
        assert_eq!(
            api.call_as(None, "GET", "/api/agent-runs", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(api.get("/api/agent-runs").await.0, StatusCode::OK);
    }
}
