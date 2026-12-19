//! Tests for offloading: the `offload_*` tools on the MCP endpoint, the queue
//! behind them and its settings route. A fake executor stands in for the
//! model, and holds each task until the test lets it finish.

use std::sync::{Arc, Mutex};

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
use yarvis_server::features::offload::store::{OffloadTask, claim_next};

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
        _state: &AppState,
        task: &OffloadTask,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        self.started.lock().unwrap().push(task.task.clone());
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
        let mut api = Api::new().await;
        let gate = Arc::new(Gate::default());
        api.state.offload = State::with_executor(gate.clone());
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
    let gate = offload.gate.clone();
    let waiting = offload.mcp.ok(
        "offload_status",
        json!({ "taskId": task["taskId"], "waitSeconds": 60 }),
        &[],
    );
    let release = async {
        // Released only after the wait has started reading.
        tokio::task::yield_now().await;
        gate.release(1);
    };
    let (answer, ()) = tokio::join!(waiting, release);
    assert_eq!(answer["status"], "succeeded");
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

mod config_route {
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
