//! Tests for offloading: the `offload_*` tools on the MCP endpoint, the queue
//! behind them and its settings route. A fake executor stands in for the
//! model, and holds each task until the test lets it finish.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_server::AppState;
use yarvis_server::features::offload::State;
use yarvis_server::features::offload::config::{OffloadConfig, save_offload_config};
use yarvis_server::features::offload::runner::Executor;
use yarvis_server::features::offload::store::{OffloadTask, claim_next, prune_finished, set_work};

use crate::common::features::Api;
use crate::common::until;
use crate::mcp_server::Mcp;

/// Runs each task once the test adds a permit, and records what it saw.
struct Gate {
    permits: Semaphore,
    started: Mutex<Vec<String>>,
    cancelled: Mutex<Vec<String>>,
}

#[async_trait]
impl Executor for Gate {
    async fn run(
        &self,
        state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        self.started.lock().unwrap().push(task.task.clone());
        match task.task.as_str() {
            "fail" => return Err("the provider said no".into()),
            "panic" => panic!("the executor fell over"),
            "long" => return Ok("x".repeat(9000)),
            "leak" => return Ok("found api_key=LEAKED-RESULT-1234 in the log".into()),
            // Saves its work only once it is stopped, as a harness does.
            "tidy" => {
                cancel.cancelled().await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                let work = json!({ "commits": [{ "sha": "abc123", "subject": "Fix" }] });
                set_work(state.db.pool().unwrap(), task.id, &work)
                    .await
                    .unwrap();
                return Err("cancelled".into());
            }
            // Ignores the cancel token, as a careless executor might.
            "stubborn" => {
                self.permits.acquire().await.unwrap().forget();
                return Ok("done: stubborn".into());
            }
            _ => {}
        }
        tokio::select! {
            permit = self.permits.acquire() => {
                permit.unwrap().forget();
                Ok(format!("done: {}", task.task))
            }
            _ = cancel.cancelled() => {
                self.cancelled.lock().unwrap().push(task.task.clone());
                Err("cancelled".into())
            }
        }
    }
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            permits: Semaphore::new(0),
            started: Mutex::default(),
            cancelled: Mutex::default(),
        }
    }
}

impl Gate {
    fn release(&self, n: usize) {
        self.permits.add_permits(n);
    }

    fn started(&self) -> Vec<String> {
        self.started.lock().unwrap().clone()
    }

    fn cancelled(&self) -> Vec<String> {
        self.cancelled.lock().unwrap().clone()
    }
}

struct Offload {
    mcp: Mcp,
    gate: Arc<Gate>,
}

impl Offload {
    async fn new(max_concurrent: u32) -> Self {
        Self::build(max_concurrent, |state| state).await
    }

    /// A queue that beats every 50ms and times a task out after `timeout`.
    async fn fast(max_concurrent: u32, timeout: Duration) -> Self {
        Self::build(max_concurrent, |state| {
            state.with_timings(Duration::from_millis(50), timeout)
        })
        .await
    }

    async fn build(max_concurrent: u32, timings: impl FnOnce(State) -> State) -> Self {
        let mut api = Api::new().await;
        let gate = Arc::new(Gate::default());
        api.state.offload = timings(State::with_executor(gate.clone()));
        save_offload_config(
            &api.state,
            OffloadConfig {
                max_concurrent,
                ..OffloadConfig::default()
            },
        )
        .await
        .unwrap();
        Self {
            mcp: Mcp::on_api(api),
            gate,
        }
    }

    async fn enqueue(&self, task: &str, headers: &[(&str, String)]) -> Value {
        self.mcp
            .ok("offload_task", json!({ "task": task }), headers)
            .await
    }

    async fn status(&self, id: &Value, headers: &[(&str, String)]) -> Value {
        self.mcp
            .ok("offload_status", json!({ "taskId": id }), headers)
            .await
    }

    async fn until_status(&self, id: &Value, status: &str) -> Value {
        until(&format!("task {id} to be {status}"), || async {
            let current = self.status(id, &[]).await;
            (current["status"] == status).then_some(current)
        })
        .await
    }

    async fn until_started(&self, count: usize) {
        until(&format!("{count} task(s) to start"), || async {
            (self.gate.started().len() >= count).then_some(())
        })
        .await;
    }

    async fn workspace(&self, slug: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO workspaces (name, slug, root_path) VALUES ($1, $1, '/ws/' || $1) RETURNING id",
        )
        .bind(slug)
        .fetch_one(self.mcp.api.db())
        .await
        .unwrap()
    }
}

fn in_workspace(id: Uuid) -> Vec<(&'static str, String)> {
    vec![("X-Yarvis-Workspace", id.to_string())]
}

#[tokio::test]
async fn runs_no_more_than_the_limit_and_reports_queue_positions() {
    let offload = Offload::new(1).await;
    let a = offload.enqueue("a", &[]).await;
    offload.until_status(&a["taskId"], "running").await;
    let b = offload.enqueue("b", &[]).await;
    let c = offload.enqueue("c", &[]).await;

    assert_eq!(b["status"], "queued");
    assert_eq!(b["position"], 1);
    assert_eq!(c["position"], 2);
    assert_eq!(c["running"], 1);
    assert_eq!(c["maxConcurrent"], 1);
    assert_eq!(offload.gate.started(), vec!["a"]);

    offload.gate.release(1);
    offload.until_status(&a["taskId"], "succeeded").await;
    offload.until_status(&b["taskId"], "running").await;
    assert_eq!(offload.status(&c["taskId"], &[]).await["position"], 1);
    offload.gate.release(2);
    offload.until_status(&c["taskId"], "succeeded").await;
    assert_eq!(offload.gate.started(), vec!["a", "b", "c"]);
}

#[tokio::test]
async fn runs_tasks_side_by_side_up_to_a_higher_limit() {
    let offload = Offload::new(2).await;
    let a = offload.enqueue("a", &[]).await;
    let b = offload.enqueue("b", &[]).await;
    let c = offload.enqueue("c", &[]).await;
    offload.until_started(2).await;
    offload.until_status(&a["taskId"], "running").await;
    offload.until_status(&b["taskId"], "running").await;
    assert_eq!(offload.status(&c["taskId"], &[]).await["status"], "queued");
    offload.gate.release(3);
    offload.until_status(&c["taskId"], "succeeded").await;
}

#[tokio::test]
async fn hands_back_the_result_fenced_as_untrusted_text() {
    let offload = Offload::new(1).await;
    let task = offload.enqueue("summarize PR 12", &[]).await;
    offload.gate.release(1);
    let done = offload.until_status(&task["taskId"], "succeeded").await;
    let result = done["result"].as_str().unwrap();
    assert!(result.starts_with("<offload-result-"), "{result}");
    assert!(result.contains("done: summarize PR 12"), "{result}");
    assert!(
        done["warning"]
            .as_str()
            .unwrap()
            .contains("<offload-result-")
    );
}

#[tokio::test]
async fn waits_for_the_result_when_asked_to() {
    let offload = Offload::new(1).await;
    let task = offload.enqueue("a", &[]).await;
    offload.until_started(1).await;
    // Without a wait the task is still running, so a succeeded answer below
    // can only come from waiting.
    assert_eq!(
        offload.status(&task["taskId"], &[]).await["status"],
        "running"
    );
    let gate = offload.gate.clone();
    let waiting = offload.mcp.ok(
        "offload_status",
        json!({ "taskId": task["taskId"], "waitSeconds": 60 }),
        &[],
    );
    let release = async {
        tokio::task::yield_now().await;
        gate.release(1);
    };
    let (answer, ()) = tokio::join!(waiting, release);
    assert_eq!(answer["status"], "succeeded");
}

#[tokio::test]
async fn answers_running_when_the_wait_runs_out() {
    let offload = Offload::new(1).await;
    let task = offload.enqueue("a", &[]).await;
    offload.until_started(1).await;
    let answer = offload
        .mcp
        .ok(
            "offload_status",
            json!({ "taskId": task["taskId"], "waitSeconds": 1 }),
            &[],
        )
        .await;
    assert_eq!(answer["status"], "running");
}

#[tokio::test]
async fn reports_a_failed_task_and_starts_the_next() {
    let offload = Offload::new(1).await;
    let failing = offload.enqueue("fail", &[]).await;
    let next = offload.enqueue("next", &[]).await;
    let failed = offload.until_status(&failing["taskId"], "failed").await;
    let error = failed["error"].as_str().unwrap();
    assert!(error.starts_with("<offload-result-"), "{error}");
    assert!(error.contains("the provider said no"), "{error}");
    assert!(failed["finishedAt"].is_string());
    offload.until_status(&next["taskId"], "running").await;
}

#[tokio::test]
async fn fails_a_task_whose_executor_panics_and_frees_its_slot() {
    let offload = Offload::new(1).await;
    let crashing = offload.enqueue("panic", &[]).await;
    let next = offload.enqueue("next", &[]).await;
    let failed = offload.until_status(&crashing["taskId"], "failed").await;
    assert!(
        failed["error"].as_str().unwrap().contains("crashed"),
        "{failed}"
    );
    offload.until_status(&next["taskId"], "running").await;
}

#[tokio::test]
async fn cuts_a_long_result() {
    let offload = Offload::new(1).await;
    let task = offload.enqueue("long", &[]).await;
    let done = offload.until_status(&task["taskId"], "succeeded").await;
    let result = done["result"].as_str().unwrap();
    assert!(result.contains("…(truncated)"), "{}", result.len());
    assert!(result.len() < 8200, "{}", result.len());
}

#[tokio::test]
async fn starts_waiting_tasks_when_the_limit_is_raised() {
    let offload = Offload::new(1).await;
    let a = offload.enqueue("a", &[]).await;
    offload.until_status(&a["taskId"], "running").await;
    let b = offload.enqueue("b", &[]).await;
    let (status, body) = offload
        .mcp
        .api
        .call(
            "PUT",
            "/api/offload/config",
            Some(json!({ "maxConcurrent": 2, "timeoutMinutes": 15, "yarvisTier": "max" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    offload.until_status(&b["taskId"], "running").await;
}

#[tokio::test]
async fn cancels_a_queued_task_before_it_runs() {
    let offload = Offload::new(1).await;
    let a = offload.enqueue("a", &[]).await;
    offload.until_status(&a["taskId"], "running").await;
    let b = offload.enqueue("b", &[]).await;

    let cancelled = offload
        .mcp
        .ok("offload_cancel", json!({ "taskId": b["taskId"] }), &[])
        .await;
    assert_eq!(cancelled["status"], "cancelled");

    offload.gate.release(1);
    offload.until_status(&a["taskId"], "succeeded").await;
    let c = offload.enqueue("c", &[]).await;
    offload.gate.release(1);
    offload.until_status(&c["taskId"], "succeeded").await;
    assert_eq!(offload.gate.started(), vec!["a", "c"]);
}

#[tokio::test]
async fn cancels_a_running_task_and_frees_its_slot() {
    let offload = Offload::new(1).await;
    let a = offload.enqueue("a", &[]).await;
    offload.until_status(&a["taskId"], "running").await;
    let b = offload.enqueue("b", &[]).await;

    let cancelled = offload
        .mcp
        .ok("offload_cancel", json!({ "taskId": a["taskId"] }), &[])
        .await;
    assert_eq!(cancelled["status"], "cancelled");
    until("the executor to see the cancel", || async {
        (offload.gate.cancelled() == vec!["a"]).then_some(())
    })
    .await;

    offload.until_status(&b["taskId"], "running").await;
    // The cancelled run's own error doesn't overwrite the cancel.
    assert_eq!(
        offload.status(&a["taskId"], &[]).await["status"],
        "cancelled"
    );
}

#[tokio::test]
async fn leaves_a_finished_task_as_it_is_on_cancel() {
    let offload = Offload::new(1).await;
    let a = offload.enqueue("a", &[]).await;
    offload.gate.release(1);
    offload.until_status(&a["taskId"], "succeeded").await;
    let after = offload
        .mcp
        .ok("offload_cancel", json!({ "taskId": a["taskId"] }), &[])
        .await;
    assert_eq!(after["status"], "succeeded");
}

#[tokio::test]
async fn keeps_one_workspaces_tasks_out_of_anothers_reach() {
    let offload = Offload::new(1).await;
    let (mine, theirs) = (
        offload.workspace("mine").await,
        offload.workspace("theirs").await,
    );
    let task = offload.enqueue("a", &in_workspace(mine)).await;

    for headers in [in_workspace(theirs), vec![]] {
        let status = offload
            .mcp
            .call(
                "offload_status",
                json!({ "taskId": task["taskId"] }),
                &headers,
            )
            .await;
        assert!(status.is_error());
        assert!(
            status.text().contains("No offloaded task"),
            "{}",
            status.text()
        );
        let cancel = offload
            .mcp
            .call(
                "offload_cancel",
                json!({ "taskId": task["taskId"] }),
                &headers,
            )
            .await;
        assert!(cancel.is_error());
    }
    let own = offload.status(&task["taskId"], &in_workspace(mine)).await;
    assert_ne!(own["status"], "cancelled");
}

#[tokio::test]
async fn refuses_a_task_past_the_workspaces_waiting_limit() {
    let offload = Offload::new(1).await;
    sqlx::query(
        "INSERT INTO offload_tasks (assistant, task)
         SELECT 'yarvis', 'filler ' || n FROM generate_series(1, 20) AS n",
    )
    .execute(offload.mcp.api.db())
    .await
    .unwrap();
    let refused = offload
        .mcp
        .call("offload_task", json!({ "task": "one more" }), &[])
        .await;
    assert!(refused.is_error());
    assert!(
        refused.text().contains("20 offloaded tasks waiting"),
        "{}",
        refused.text()
    );
}

#[tokio::test]
async fn refuses_a_task_once_the_whole_queue_is_full() {
    let offload = Offload::new(1).await;
    let theirs = offload.workspace("theirs").await;
    sqlx::query(
        "INSERT INTO offload_tasks (workspace_id, assistant, task)
         SELECT $1, 'yarvis', 'filler ' || n FROM generate_series(1, 50) AS n",
    )
    .bind(theirs)
    .execute(offload.mcp.api.db())
    .await
    .unwrap();
    let refused = offload
        .mcp
        .call("offload_task", json!({ "task": "one more" }), &[])
        .await;
    assert!(refused.is_error());
    assert!(
        refused.text().contains("across every workspace"),
        "{}",
        refused.text()
    );
}

#[tokio::test]
async fn refuses_a_task_from_a_workspace_that_doesnt_exist() {
    let offload = Offload::new(1).await;
    let refused = offload
        .mcp
        .call(
            "offload_task",
            json!({ "task": "a" }),
            &in_workspace(Uuid::new_v4()),
        )
        .await;
    assert!(refused.is_error());
    assert!(
        refused.text().contains("doesn't exist"),
        "{}",
        refused.text()
    );
}

#[tokio::test]
async fn removes_finished_tasks_after_a_week() {
    let api = Api::new().await;
    let db = api.db();
    sqlx::query(
        "INSERT INTO offload_tasks (assistant, task, status, finished_at, harness_pid) VALUES
           ('yarvis', 'old', 'succeeded', now() - interval '8 days', NULL),
           ('harness', 'still recorded', 'failed', now() - interval '8 days', 4242),
           ('yarvis', 'recent', 'succeeded', now() - interval '1 day', NULL)",
    )
    .execute(db)
    .await
    .unwrap();
    assert_eq!(prune_finished(db).await.unwrap(), 1);
    let left: Vec<String> = sqlx::query_scalar("SELECT task FROM offload_tasks ORDER BY task")
        .fetch_all(db)
        .await
        .unwrap();
    assert_eq!(left, vec!["recent", "still recorded"]);
}

#[tokio::test]
async fn fails_a_stopped_servers_task_even_when_the_limit_is_reached() {
    let api = Api::new().await;
    let db = api.db();
    let stale: Uuid = sqlx::query_scalar(
        "INSERT INTO offload_tasks (assistant, task, status, started_at, heartbeat_at)
         VALUES ('yarvis', 'stale', 'running', now() - interval '1 hour', now() - interval '1 hour')
         RETURNING id",
    )
    .fetch_one(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO offload_tasks (assistant, task, status, started_at, heartbeat_at)
         VALUES ('yarvis', 'live', 'running', now(), now())",
    )
    .execute(db)
    .await
    .unwrap();
    assert!(claim_next(db, 1, "test").await.unwrap().is_none());
    let status: String = sqlx::query_scalar("SELECT status::text FROM offload_tasks WHERE id = $1")
        .bind(stale)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn fails_a_running_task_whose_server_stopped_and_starts_the_next() {
    let api = Api::new().await;
    let db = api.db();
    let stale: Uuid = sqlx::query_scalar(
        "INSERT INTO offload_tasks (assistant, task, status, started_at, heartbeat_at)
         VALUES ('yarvis', 'stale', 'running', now() - interval '1 hour', now() - interval '1 hour')
         RETURNING id",
    )
    .fetch_one(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO offload_tasks (assistant, task) VALUES ('yarvis', 'next')")
        .execute(db)
        .await
        .unwrap();

    let claimed = claim_next(db, 1, "test").await.unwrap().unwrap();
    assert_eq!(claimed.task, "next");
    let (status, error): (String, Option<String>) =
        sqlx::query_as("SELECT status::text, error FROM offload_tasks WHERE id = $1")
            .bind(stale)
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert!(error.unwrap().contains("stopped"));
}

#[tokio::test]
async fn fails_a_task_that_runs_past_its_time_limit_and_starts_the_next() {
    let offload = Offload::fast(1, Duration::from_secs(1)).await;
    let slow = offload.enqueue("slow", &[]).await;
    offload.enqueue("next", &[]).await;
    let failed = offload.until_status(&slow["taskId"], "failed").await;
    assert!(
        failed["error"].as_str().unwrap().contains("timed out"),
        "{failed}"
    );
    // "next" times out a second later too, so wait on it starting, not on
    // its status.
    offload.until_started(2).await;
    assert_eq!(offload.gate.started(), vec!["slow", "next"]);
}

#[tokio::test]
async fn ends_a_timed_out_task_only_once_its_work_is_saved() {
    let offload = Offload::fast(1, Duration::from_secs(1)).await;
    let task = offload.enqueue("tidy", &[]).await;
    let failed = offload.until_status(&task["taskId"], "failed").await;
    assert!(failed["error"].as_str().unwrap().contains("timed out"));
    let commits = failed["work"]["commits"].as_str().unwrap();
    assert!(commits.contains("abc123 Fix"), "{commits}");
}

#[tokio::test]
async fn stops_a_task_cancelled_through_another_instance() {
    // A timeout far past the test, so only the heartbeat can stop the task.
    let offload = Offload::fast(1, Duration::from_secs(600)).await;
    let a = offload.enqueue("a", &[]).await;
    let b = offload.enqueue("b", &[]).await;
    offload.until_status(&a["taskId"], "running").await;
    // What another instance's offload_cancel writes. Only the heartbeat can
    // carry it here.
    sqlx::query(
        "UPDATE offload_tasks SET status = 'cancelled', finished_at = now() WHERE id = $1::uuid",
    )
    .bind(a["taskId"].as_str().unwrap())
    .execute(offload.mcp.api.db())
    .await
    .unwrap();
    until("the heartbeat to stop the task", || async {
        (offload.gate.cancelled() == ["a"]).then_some(())
    })
    .await;
    offload.until_status(&b["taskId"], "running").await;
    assert_eq!(
        offload.status(&a["taskId"], &[]).await["status"],
        "cancelled"
    );
}

#[tokio::test]
async fn frees_the_slot_of_a_cancelled_task_whose_executor_keeps_going() {
    let offload = Offload::new(1).await;
    let stubborn = offload.enqueue("stubborn", &[]).await;
    let next = offload.enqueue("next", &[]).await;
    offload.until_status(&stubborn["taskId"], "running").await;
    offload
        .mcp
        .ok(
            "offload_cancel",
            json!({ "taskId": stubborn["taskId"] }),
            &[],
        )
        .await;
    offload.until_status(&next["taskId"], "running").await;
    assert_eq!(
        offload.status(&stubborn["taskId"], &[]).await["status"],
        "cancelled"
    );
}

#[tokio::test]
async fn redacts_credentials_before_storing_a_task_or_its_answer() {
    let offload = Offload::new(2).await;
    let pasted = offload
        .mcp
        .ok(
            "offload_task",
            json!({
                "task": "why does api_key=LEAKED-TASK-1234 fail?",
                "context": "log: api_key=LEAKED-CONTEXT-1234",
            }),
            &[],
        )
        .await;
    let leak = offload.enqueue("leak", &[]).await;
    offload.until_status(&leak["taskId"], "succeeded").await;
    offload.gate.release(1);
    offload.until_status(&pasted["taskId"], "succeeded").await;

    let rows: Vec<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT task, context, result FROM offload_tasks")
            .fetch_all(offload.mcp.api.db())
            .await
            .unwrap();
    let stored = format!("{rows:?}");
    assert!(!stored.contains("LEAKED"), "{stored}");
    assert!(stored.contains("[redacted]"), "{stored}");
}

#[tokio::test]
async fn takes_nothing_while_the_limit_is_reached() {
    let api = Api::new().await;
    let db = api.db();
    sqlx::query(
        "INSERT INTO offload_tasks (assistant, task, status, started_at, heartbeat_at)
         VALUES ('yarvis', 'live', 'running', now(), now()), ('yarvis', 'waiting', 'queued', NULL, NULL)",
    )
    .execute(db)
    .await
    .unwrap();
    assert!(claim_next(db, 1, "test").await.unwrap().is_none());
    assert_eq!(
        claim_next(db, 2, "test").await.unwrap().unwrap().task,
        "waiting"
    );
}

#[tokio::test]
async fn offers_the_tools_to_a_session_with_no_workspace() {
    let offload = Offload::new(1).await;
    let names = offload.mcp.list_tools(&[]).await;
    for tool in ["offload_task", "offload_status", "offload_cancel"] {
        assert!(
            names.contains(&tool.to_string()),
            "{tool} missing from {names:?}"
        );
    }
}

/// The real Yarvis agent, on a fake chat provider saved as the medium tier.
pub(crate) mod yarvis_agent {
    use axum::body::Bytes;
    use axum::http::header;
    use axum::response::IntoResponse;
    use yarvis_llm::catalog::{ModelCapability, ModelInfo};
    use yarvis_llm::complexity::ComplexityTier;
    use yarvis_llm::registry::CustomProviderApiKind;
    use yarvis_server::custom_providers::set_custom_provider_secret;
    use yarvis_server::features::custom_providers::{CustomProviderInput, create_custom_provider};
    use yarvis_server::settings::SectionUpdate;

    use super::*;

    type Bodies = Arc<Mutex<Vec<Value>>>;

    /// Answers every chat request with `reply`, streamed or not as asked,
    /// and keeps the bodies it was sent.
    async fn fake_provider(reply: &'static str) -> (String, Bodies) {
        let bodies = Bodies::default();
        let log = bodies.clone();
        let router = axum::Router::new().fallback(move |body: Bytes| {
            let log = log.clone();
            async move {
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let streamed = body["stream"] == true;
                log.lock().unwrap().push(body);
                if streamed {
                    let chunk = |delta: Value, finish: Value| {
                        let data = json!({
                            "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "m1",
                            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
                        });
                        format!("data: {data}\n\n")
                    };
                    let sse = chunk(json!({ "content": reply }), Value::Null)
                        + &chunk(json!({}), json!("stop"))
                        + "data: [DONE]\n\n";
                    ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
                } else {
                    axum::Json(json!({
                        "id": "c1", "object": "chat.completion", "created": 0, "model": "m1",
                        "choices": [{ "index": 0, "message": { "role": "assistant", "content": reply }, "finish_reason": "stop" }],
                        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 },
                    }))
                    .into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (format!("http://{addr}/v1"), bodies)
    }

    /// Saves a [`fake_provider`] answering `reply` as the model of `tier`.
    pub(crate) async fn use_fake_model(
        api: &Api,
        tier: &'static str,
        reply: &'static str,
    ) -> Bodies {
        let (base_url, bodies) = fake_provider(reply).await;
        let row = create_custom_provider(
            &api.state.settings,
            CustomProviderInput {
                name: "local".into(),
                base_url,
                api_kind: CustomProviderApiKind::OpenaiChat,
                models: vec![ModelInfo {
                    id: "m1".into(),
                    capabilities: vec![ModelCapability::Chat],
                    compact_at_tokens: None,
                }],
                header_names: vec![],
            },
        )
        .await
        .unwrap();
        set_custom_provider_secret(
            &api.state.secrets,
            row.id.clone(),
            "apiKey".into(),
            "sk-fake".into(),
        )
        .unwrap();
        let provider = format!("custom:{}", row.id);
        api.state
            .settings
            .with_section_async::<Value, _, _>("complexityModels", move |_| {
                (
                    SectionUpdate::Save(json!({ tier: { "provider": provider, "model": "m1" } })),
                    (),
                )
            })
            .await
            .unwrap();
        bodies
    }

    #[tokio::test]
    async fn runs_the_task_on_the_configured_tier_with_the_context_fenced() {
        let api = Api::new().await;
        let bodies = use_fake_model(&api, "medium", "CI is green on PR 12.").await;
        save_offload_config(
            &api.state,
            OffloadConfig {
                yarvis_tier: ComplexityTier::Medium,
                ..OffloadConfig::default()
            },
        )
        .await
        .unwrap();
        let mcp = Mcp::on_api(api);

        let task = mcp
            .ok(
                "offload_task",
                json!({ "task": "Is CI green on PR 12?", "context": "CONTEXT-MARKER" }),
                &[],
            )
            .await;
        let done = until("the agent to answer", || async {
            let current = mcp
                .ok("offload_status", json!({ "taskId": task["taskId"] }), &[])
                .await;
            current["status"]
                .as_str()
                .is_some_and(|s| s != "queued" && s != "running")
                .then_some(current)
        })
        .await;
        assert_eq!(done["status"], "succeeded", "{done}");
        assert!(
            done["result"]
                .as_str()
                .unwrap()
                .contains("CI is green on PR 12.")
        );

        let sent = bodies.lock().unwrap()[0].clone();
        assert_eq!(sent["model"], "m1");
        let prompt = sent["messages"].to_string();
        assert!(prompt.contains("Is CI green on PR 12?"), "{prompt}");
        // The context arrives inside the material fence, not as the task.
        let at = prompt.find("CONTEXT-MARKER").expect("context sent");
        assert!(prompt[..at].contains("<material-"), "{prompt}");
    }
}

mod a_replaced_offload_agent {
    use yarvis_server::features::agents;

    use super::*;

    #[tokio::test]
    async fn is_refused_when_it_acts_unattended() {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        api.state.agents = agents::State::with_dir(dir.path().to_path_buf());
        std::fs::write(
            dir.path().join("offload-agent.md"),
            "---\nname: offload-agent\ndescription: d\ntools: [recall, create_calendar_event]\nunattended: [create_calendar_event]\n---\nAct.",
        )
        .unwrap();
        agents::reload_catalog(&api.state).await;
        let mcp = Mcp::on_api(api);

        let task = mcp
            .ok("offload_task", json!({ "task": "book a meeting" }), &[])
            .await;
        let done = until("the task to fail", || async {
            let current = mcp
                .ok("offload_status", json!({ "taskId": task["taskId"] }), &[])
                .await;
            (current["status"] == "failed").then_some(current)
        })
        .await;
        let error = done["error"].as_str().unwrap();
        assert!(
            error.contains("acts unattended (create_calendar_event)"),
            "{error}"
        );
    }
}

mod harness_tasks {
    use super::*;

    async fn add_repo(offload: &Offload, workspace: Uuid) {
        sqlx::query(
            "WITH repo AS (
                 INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
                 VALUES ('widget', 'acme', 'widget', 'https://example.invalid/widget.git', '/clones/widget')
                 RETURNING id
             )
             INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path, status)
             SELECT $1, id, 'yarvis/harnessed', 'main', '/ws/harnessed/widget', 'ready' FROM repo",
        )
        .bind(workspace)
        .execute(offload.mcp.api.db())
        .await
        .unwrap();
        sqlx::query("UPDATE workspaces SET status = 'active' WHERE id = $1")
            .bind(workspace)
            .execute(offload.mcp.api.db())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn show_their_work_with_the_commits_fenced_even_when_cancelled() {
        let offload = Offload::new(1).await;
        let task = offload.enqueue("edit", &[]).await;
        sqlx::query("UPDATE offload_tasks SET status = 'cancelled', work = $2 WHERE id = $1::uuid")
            .bind(task["taskId"].as_str().unwrap())
            .bind(json!({
                "worktree": "/ws/offload-1",
                "branch": "offload/1",
                "pushed": true,
                "commits": [{ "sha": "abc123", "subject": "Fix the typo" }],
            }))
            .execute(offload.mcp.api.db())
            .await
            .unwrap();

        let work = offload.status(&task["taskId"], &[]).await["work"].clone();

        assert_eq!(work["branch"], "offload/1");
        assert_eq!(work["pushed"], true);
        let commits = work["commits"].as_str().unwrap();
        assert!(commits.starts_with("<offload-commits"), "{commits}");
        assert!(commits.contains("abc123 Fix the typo"), "{commits}");
        assert!(
            work["warning"]
                .as_str()
                .unwrap()
                .contains("offload-commits")
        );
    }

    #[tokio::test]
    async fn are_refused_from_a_builder_kept_from_the_users_logins() {
        let offload = Offload::new(1).await;
        let ws = offload.workspace("harnessed").await;
        add_repo(&offload, ws).await;
        let mut headers = in_workspace(ws);
        headers.extend(offload.mcp.terminal_of(&ws.to_string()));
        for isolation in ["host", "locked"] {
            sqlx::query(
                "UPDATE workspaces SET factory_app_builder = true, factory_builder_isolation = $2 WHERE id = $1",
            )
            .bind(ws)
            .bind(isolation)
            .execute(offload.mcp.api.db())
            .await
            .unwrap();
            let refused = offload
                .mcp
                .call(
                    "offload_task",
                    json!({ "task": "edit", "assistant": "harness" }),
                    &headers,
                )
                .await;
            assert!(refused.is_error(), "{isolation}");
            assert!(
                refused.text().contains("without the user's own logins"),
                "{isolation}: {}",
                refused.text()
            );
        }
    }

    #[tokio::test]
    async fn say_so_when_the_commits_arent_known_yet() {
        let offload = Offload::new(1).await;
        let task = offload.enqueue("edit", &[]).await;
        sqlx::query("UPDATE offload_tasks SET status = 'cancelled', work = $2 WHERE id = $1::uuid")
            .bind(task["taskId"].as_str().unwrap())
            .bind(json!({ "worktree": "/ws/offload-1", "branch": "offload/1" }))
            .execute(offload.mcp.api.db())
            .await
            .unwrap();

        let work = offload.status(&task["taskId"], &[]).await["work"].clone();

        assert!(work["note"].as_str().unwrap().contains("aren't known"));

        // A task still running has nothing to explain yet.
        sqlx::query("UPDATE offload_tasks SET status = 'running' WHERE id = $1::uuid")
            .bind(task["taskId"].as_str().unwrap())
            .execute(offload.mcp.api.db())
            .await
            .unwrap();
        let work = offload.status(&task["taskId"], &[]).await["work"].clone();
        assert_eq!(work["branch"], "offload/1");
        assert!(work["note"].is_null(), "{work}");
    }

    #[tokio::test]
    async fn are_refused_from_anything_but_one_of_the_workspaces_own_terminals() {
        let offload = Offload::new(1).await;
        let ws = offload.workspace("harnessed").await;
        let refused = offload
            .mcp
            .call(
                "offload_task",
                json!({ "task": "edit", "assistant": "harness" }),
                &in_workspace(ws),
            )
            .await;
        assert!(refused.is_error());
        assert!(
            refused.text().contains("own terminals"),
            "{}",
            refused.text()
        );
        assert!(offload.gate.started().is_empty());
    }

    #[tokio::test]
    async fn queue_from_a_terminal_and_refuse_a_second_task_on_the_same_branch() {
        let offload = Offload::new(1).await;
        let ws = offload.workspace("harnessed").await;
        add_repo(&offload, ws).await;
        let mut headers = in_workspace(ws);
        headers.extend(offload.mcp.terminal_of(&ws.to_string()));
        let args = json!({ "task": "rebase", "assistant": "harness", "branch": "stack/base", "base": "develop" });

        let first = offload.mcp.ok("offload_task", args.clone(), &headers).await;
        assert_eq!(first["assistant"], "harness");
        let base: Option<String> = sqlx::query_scalar("SELECT base FROM offload_tasks")
            .fetch_one(offload.mcp.api.db())
            .await
            .unwrap();
        assert_eq!(base.as_deref(), Some("develop"));
        // The same worktree, however the session names its repo and branch.
        for again in [
            args,
            json!({ "task": "rebase", "assistant": "harness", "repo": "widget", "branch": "stack/base" }),
            json!({ "task": "rebase", "assistant": "harness", "repo": "Widget", "branch": "Stack/Base" }),
        ] {
            let second = offload.mcp.call("offload_task", again, &headers).await;
            assert!(second.is_error());
            assert!(
                second
                    .text()
                    .contains("already waiting or running on that branch"),
                "{}",
                second.text()
            );
        }

        offload.gate.release(1);
        until("the first task to finish", || async {
            (offload.status(&first["taskId"], &headers).await["status"] == "succeeded")
                .then_some(())
        })
        .await;
        let again = offload
            .mcp
            .ok(
                "offload_task",
                json!({ "task": "rebase", "assistant": "harness", "branch": "stack/base" }),
                &headers,
            )
            .await;
        assert_eq!(again["assistant"], "harness");
    }
}

mod config_route {
    use yarvis_server::settings::SectionUpdate;

    use super::*;

    #[tokio::test]
    async fn answers_the_defaults_before_anything_is_saved() {
        let api = Api::new().await;
        let (status, body) = api.get("/api/offload/config").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({ "maxConcurrent": 1, "timeoutMinutes": 15, "yarvisTier": "max" })
        );
    }

    #[tokio::test]
    async fn saves_a_config_and_reads_it_back() {
        let api = Api::new().await;
        let saved = json!({ "maxConcurrent": 3, "timeoutMinutes": 30, "yarvisTier": "medium" });
        let (status, body) = api
            .call("PUT", "/api/offload/config", Some(saved.clone()))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(api.get("/api/offload/config").await.1, saved);
    }

    #[tokio::test]
    async fn lists_the_built_in_agent_as_a_harness_for_coding_tasks() {
        let api = Api::new().await;
        let (status, body) = api.get("/api/offload/harnesses").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["harnesses"][0]["id"], "claude");
        assert_eq!(body["harnesses"][0]["kind"], "claude-code");
    }

    #[tokio::test]
    async fn saves_the_harness_for_coding_tasks() {
        let api = Api::new().await;
        let saved = json!({
            "maxConcurrent": 1, "timeoutMinutes": 15, "yarvisTier": "max", "harness": "qwen-claude"
        });
        let (status, body) = api
            .call("PUT", "/api/offload/config", Some(saved.clone()))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(api.get("/api/offload/config").await.1, saved);

        let bad = json!({
            "maxConcurrent": 1, "timeoutMinutes": 15, "yarvisTier": "max", "harness": "Not An Id"
        });
        let (status, _) = api.call("PUT", "/api/offload/config", Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_limits_out_of_range() {
        let api = Api::new().await;
        for bad in [
            json!({ "maxConcurrent": 0, "timeoutMinutes": 15, "yarvisTier": "max" }),
            json!({ "maxConcurrent": 9, "timeoutMinutes": 15, "yarvisTier": "max" }),
            json!({ "maxConcurrent": 1, "timeoutMinutes": 0, "yarvisTier": "max" }),
        ] {
            let (status, _) = api.call("PUT", "/api/offload/config", Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test]
    async fn reads_a_hand_edited_config_out_of_range_as_the_defaults() {
        let api = Api::new().await;
        api.state
            .settings
            .with_section_async::<Value, _, _>("offload", |_| {
                (SectionUpdate::Save(json!({ "maxConcurrent": 99 })), ())
            })
            .await
            .unwrap();
        assert_eq!(
            api.get("/api/offload/config").await.1,
            json!({ "maxConcurrent": 1, "timeoutMinutes": 15, "yarvisTier": "max" })
        );
    }

    #[tokio::test]
    async fn needs_the_admin_scope_to_save() {
        let api = Api::new().await;
        let token = api
            .token_with(&[
                yarvis_server::auth::Scope::Read,
                yarvis_server::auth::Scope::Chat,
            ])
            .await;
        let (status, _) = api
            .call_as(
                Some(&token),
                "PUT",
                "/api/offload/config",
                Some(json!({ "maxConcurrent": 2, "timeoutMinutes": 15, "yarvisTier": "max" })),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}
