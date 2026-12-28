//! Tests for the scheduled jobs' own work.

// agentJobs.test.ts: running a user's job through the scheduler.
mod agent_job_runs {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use chrono::Utc;
    use yarvis_server::features::jobs::agent_jobs::*;
    use yarvis_server::features::jobs::runners::{AgentJobRunInput, AgentJobRunner, RunnerSet};
    use yarvis_server::features::jobs::scheduler::{
        JobLane, JobTrigger, RunOutcome, RunStatus, Scheduler, run_job,
    };
    use yarvis_server::features::jobs::store::get_job_run;

    use crate::common::features::Api;

    fn input() -> AgentJobInput {
        AgentJobInput {
            name: "morning sweep".into(),
            description: None,
            cron: "0 9 * * *".into(),
            prompt: "summarize what is waiting for me".into(),
            enabled: true,
            target: AgentJobTarget::Yarvis { specialist: None },
        }
    }

    /// Runners that answer without a provider or a child process.
    fn runners(yarvis: AgentJobRunner) -> RunnerSet {
        RunnerSet {
            yarvis,
            claude_code: Arc::new(|_| Box::pin(async { Err("the wrong runner was used".into()) })),
        }
    }

    fn answering(answer: Result<&'static str, &'static str>) -> RunnerSet {
        runners(Arc::new(move |_| {
            Box::pin(async move { answer.map(str::to_string).map_err(str::to_string) })
        }))
    }

    async fn run(api: &Api, job: AgentJob, runners: RunnerSet, trigger: JobTrigger) -> RunOutcome {
        let definition = to_job_definition(job, runners, RUN_TIMEOUT);
        run_job(&definition, &api.state, Utc::now(), trigger)
            .await
            .unwrap()
    }

    async fn runs(api: &Api, job: &AgentJob) -> Vec<AgentJobRun> {
        list_agent_job_runs(api.db(), job.id, 50).await.unwrap()
    }

    #[tokio::test]
    async fn records_the_agents_answer_as_the_runs_output() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let outcome = run(
            &api,
            job.clone(),
            answering(Ok("three PRs need review")),
            JobTrigger::Manual,
        )
        .await;
        assert_eq!(outcome.status, RunStatus::Ok);
        let stored = &runs(&api, &job).await[0];
        assert_eq!(stored.status, "ok");
        assert_eq!(stored.output.as_deref(), Some("three PRs need review"));
        assert_eq!(stored.trigger, "manual");
        assert!(stored.finished_at.is_some());
    }

    #[tokio::test]
    async fn records_a_failure_with_the_reason_and_reports_it_to_the_scheduler() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let outcome = run(
            &api,
            job.clone(),
            answering(Err("no chat model is configured")),
            JobTrigger::Schedule,
        )
        .await;
        assert_eq!(outcome.status, RunStatus::Error);
        let stored = &runs(&api, &job).await[0];
        assert_eq!(stored.status, "error");
        assert!(
            stored
                .error
                .as_deref()
                .unwrap()
                .contains("no chat model is configured")
        );
    }

    #[tokio::test]
    async fn refuses_a_second_copy_while_one_is_already_running() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let (release, released) = tokio::sync::watch::channel(false);
        let slow = runners(Arc::new(move |_| {
            let mut released = released.clone();
            Box::pin(async move {
                released.wait_for(|r| *r).await.unwrap();
                Ok("done".to_string())
            })
        }));
        let first = {
            let (state, definition) = (
                api.state.clone(),
                to_job_definition(job.clone(), slow, RUN_TIMEOUT),
            );
            tokio::spawn(async move {
                run_job(&definition, &state, Utc::now(), JobTrigger::Schedule).await
            })
        };
        crate::common::until("the first run to open its row", || async {
            (!runs(&api, &job).await.is_empty()).then_some(())
        })
        .await;
        let second = run(&api, job.clone(), answering(Ok("done")), JobTrigger::Manual).await;
        assert_eq!(second.status, RunStatus::Busy);
        release.send(true).unwrap();
        assert_eq!(first.await.unwrap().unwrap().status, RunStatus::Ok);
    }

    #[tokio::test]
    async fn hands_the_jobs_prompt_and_target_to_the_runner() {
        let api = Api::new().await;
        let job = create_agent_job(
            api.db(),
            AgentJobInput {
                prompt: "check the release".into(),
                ..input()
            },
        )
        .await
        .unwrap();
        let seen = Arc::new(Mutex::new(None));
        let recorder = {
            let seen = seen.clone();
            runners(Arc::new(move |input: AgentJobRunInput| {
                *seen.lock().unwrap() = Some((input.prompt, input.target));
                Box::pin(async { Ok(String::new()) })
            }))
        };
        run(&api, job, recorder, JobTrigger::Schedule).await;
        assert_eq!(
            seen.lock().unwrap().clone(),
            Some((
                "check the release".to_string(),
                AgentJobTarget::Yarvis { specialist: None }
            ))
        );
    }

    #[tokio::test]
    async fn a_scheduled_run_uses_the_job_as_it_is_once_its_turn_comes() {
        let api = Api::new().await;
        let queued = create_agent_job(api.db(), input()).await.unwrap();
        let edited = AgentJobInput {
            prompt: "the new prompt".into(),
            ..input()
        };
        update_agent_job(api.db(), queued.id, edited.clone())
            .await
            .unwrap();
        let echo = || {
            runners(Arc::new(|input: AgentJobRunInput| {
                Box::pin(async move { Ok(input.prompt) })
            }))
        };
        run(&api, queued.clone(), echo(), JobTrigger::Schedule).await;
        assert_eq!(
            runs(&api, &queued).await[0].output.as_deref(),
            Some("the new prompt")
        );

        let paused = AgentJobInput {
            enabled: false,
            ..edited
        };
        update_agent_job(api.db(), queued.id, paused).await.unwrap();
        let outcome = run(&api, queued.clone(), echo(), JobTrigger::Schedule).await;
        assert_eq!(outcome.status, RunStatus::Skipped);
        assert_eq!(runs(&api, &queued).await.len(), 1);
    }

    #[tokio::test]
    async fn waits_for_a_model_slot() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let definition = to_job_definition(job, answering(Ok("done")), RUN_TIMEOUT);
        assert_eq!(definition.lane, JobLane::Model);
    }

    #[tokio::test]
    async fn leases_under_the_jobs_id_so_renaming_it_keeps_the_same_lease() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        run(&api, job.clone(), answering(Ok("ok")), JobTrigger::Manual).await;
        let names: Vec<String> = sqlx::query_scalar("SELECT name FROM job_runs")
            .fetch_all(api.db())
            .await
            .unwrap();
        assert_eq!(names, [job_scheduler_name(job.id)]);
    }

    #[tokio::test]
    async fn stops_a_run_that_outlasts_its_timeout() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        let waits_for_cancel = runners(Arc::new(|input: AgentJobRunInput| {
            Box::pin(async move {
                input.cancel.cancelled().await;
                Err("cancelled".to_string())
            })
        }));
        let definition =
            to_job_definition(job.clone(), waits_for_cancel, Duration::from_millis(50));
        let outcome = run_job(&definition, &api.state, Utc::now(), JobTrigger::Manual)
            .await
            .unwrap();
        assert_eq!(outcome.status, RunStatus::Error);
        let stored = &runs(&api, &job).await[0];
        assert!(stored.error.as_deref().unwrap().contains("took longer"));
    }

    // a stored config this build can't read

    #[tokio::test]
    async fn lists_but_refuses_to_run_rather_than_falling_back_to_the_widest_agent() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        sqlx::query("UPDATE scheduled_jobs SET agent_kind = 'somebody-elses-agent' WHERE id = $1")
            .bind(job.id)
            .execute(api.db())
            .await
            .unwrap();
        let listed = list_agent_jobs(api.db()).await.unwrap().remove(0);
        assert!(matches!(listed.target, AgentJobTarget::Yarvis { .. }));
        let outcome = run(
            &api,
            listed,
            answering(Ok("should never run")),
            JobTrigger::Manual,
        )
        .await;
        assert_eq!(outcome.status, RunStatus::Error);
        let stored = &runs(&api, &job).await[0];
        assert!(stored.error.as_deref().unwrap().contains("can't be read"));
    }

    // what a run stores

    #[tokio::test]
    async fn scrubs_a_credential_out_of_the_agents_answer_before_keeping_it() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        run(
            &api,
            job.clone(),
            answering(Ok(
                "the deploy used authorization: bearer abc123def456secret",
            )),
            JobTrigger::Manual,
        )
        .await;
        let output = runs(&api, &job).await[0].output.clone().unwrap();
        assert!(!output.contains("abc123def456secret"));
        assert!(output.contains("[redacted]"));
    }

    #[tokio::test]
    async fn takes_the_lease_row_with_the_job_when_it_is_deleted_after_a_run() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        run(&api, job.clone(), answering(Ok("ok")), JobTrigger::Manual).await;
        delete_agent_job(api.db(), job.id).await.unwrap();
        let leases: i64 = sqlx::query_scalar("SELECT count(*) FROM job_runs WHERE name = $1")
            .bind(job_scheduler_name(job.id))
            .fetch_one(api.db())
            .await
            .unwrap();
        assert_eq!(leases, 0);
    }

    /// The schedule anchor as the database holds it, in seconds before now.
    async fn anchor_age_secs(api: &Api, job: &AgentJob) -> Option<i64> {
        sqlx::query_scalar(
            "SELECT extract(epoch FROM now() - last_started_at)::bigint FROM job_runs WHERE name = $1",
        )
        .bind(job_scheduler_name(job.id))
        .fetch_optional(api.db())
        .await
        .unwrap()
    }

    /// Within a minute, which leaves slow CI room.
    async fn assert_anchored_just_now(api: &Api, job: &AgentJob) {
        let age = anchor_age_secs(api, job).await;
        assert!(age.is_some_and(|age| age < 60), "anchor age: {age:?}");
    }

    /// Moves the anchor back, as though the job had been saved that long ago.
    async fn backdate_anchor(api: &Api, job: &AgentJob, interval: &str) {
        sqlx::query("UPDATE job_runs SET last_started_at = now() - $2::interval WHERE name = $1")
            .bind(job_scheduler_name(job.id))
            .bind(interval)
            .execute(api.db())
            .await
            .unwrap();
    }

    async fn tick_once(api: &Api, job: &AgentJob) {
        let definition = to_job_definition(job.clone(), answering(Ok("done")), RUN_TIMEOUT);
        crate::jobs::tick(&Scheduler::default(), &[definition], api).await;
    }

    // #626: a job saved in the panel never ran, because a cron job that had
    // never started looked for a firing after each tick's own "now".
    #[tokio::test]
    async fn runs_a_saved_job_at_its_first_firing_and_then_waits_for_the_next() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        assert_anchored_just_now(&api, &job).await;

        // Saving it at 17:00 is no reason to run the 09:00 job.
        tick_once(&api, &job).await;
        assert!(runs(&api, &job).await.is_empty());

        // A day on, a 09:00 firing has passed since it was saved.
        backdate_anchor(&api, &job, "1 day").await;
        tick_once(&api, &job).await;
        let after_first = runs(&api, &job).await;
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].trigger, "schedule");
        assert_eq!(after_first[0].status, "ok");
        // The run moved the anchor up, so the next firing is tomorrow's.
        assert_anchored_just_now(&api, &job).await;

        tick_once(&api, &job).await;
        assert_eq!(runs(&api, &job).await.len(), 1);
    }

    #[tokio::test]
    async fn anchors_a_job_an_older_build_saved_without_one_so_it_runs_from_then_on() {
        let api = Api::new().await;
        let job = create_agent_job(api.db(), input()).await.unwrap();
        sqlx::query("DELETE FROM job_runs WHERE name = $1")
            .bind(job_scheduler_name(job.id))
            .execute(api.db())
            .await
            .unwrap();

        // The first tick anchors it rather than running it out of turn.
        tick_once(&api, &job).await;
        assert!(runs(&api, &job).await.is_empty());
        assert_anchored_just_now(&api, &job).await;
        let anchored = get_job_run(api.db(), &job_scheduler_name(job.id))
            .await
            .unwrap()
            .unwrap();
        assert!(anchored.lease_until.is_none(), "anchoring takes no lease");

        backdate_anchor(&api, &job, "1 day").await;
        tick_once(&api, &job).await;
        let after = runs(&api, &job).await;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].trigger, "schedule");
    }
}

// runners.test.ts: the Claude Code runner, with a fake launcher.
mod claude_code_runner {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio_util::sync::CancellationToken;
    use yarvis_server::features::jobs::agent_jobs::AgentJobTarget;
    use yarvis_server::features::jobs::runners::{
        AgentJobRunInput, ClaudeLaunch, SpawnedRun, claude_code_runner,
    };

    use crate::common::features::Api;

    struct Call {
        args: Vec<String>,
        cwd: std::path::PathBuf,
    }

    /// Records what the runner would have launched, and answers with `result`.
    fn fake(
        result: SpawnedRun,
    ) -> (
        yarvis_server::features::jobs::runners::AgentJobRunner,
        Arc<Mutex<Vec<Call>>>,
    ) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let runner = claude_code_runner(Arc::new(move |launch: ClaudeLaunch| {
            recorded.lock().unwrap().push(Call {
                args: launch.args,
                cwd: launch.cwd,
            });
            let result = result.clone();
            Box::pin(async move { Ok(result) })
        }));
        (runner, calls)
    }

    fn answered(code: i32, stdout: &str, stderr: &str) -> SpawnedRun {
        SpawnedRun {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn target(cwd: &std::path::Path) -> AgentJobTarget {
        AgentJobTarget::ClaudeCode {
            cwd: cwd.to_string_lossy().into_owned(),
            model: None,
            permission_mode: None,
        }
    }

    async fn input(target: AgentJobTarget, prompt: &str) -> AgentJobRunInput {
        AgentJobRunInput {
            state: Api::without_db().await.state,
            target,
            prompt: prompt.into(),
            cancel: CancellationToken::new(),
            timeout: Duration::from_secs(1),
        }
    }

    #[tokio::test]
    async fn passes_the_prompt_as_one_argument_and_asks_for_json() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, calls) = fake(answered(0, r#"{"result":"ok"}"#, ""));
        let output = runner(input(target(dir.path()), "check the deploy; rm -rf /").await)
            .await
            .unwrap();
        assert_eq!(output, "ok");
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls[0].args[..4],
            [
                "-p",
                "check the deploy; rm -rf /",
                "--output-format",
                "json"
            ]
        );
        assert_eq!(calls[0].cwd, dir.path());
    }

    #[tokio::test]
    async fn denies_the_headless_run_the_mcp_servers_and_the_delegation_tool() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, calls) = fake(answered(0, r#"{"result":"ok"}"#, ""));
        runner(input(target(dir.path()), "go").await).await.unwrap();
        let args = calls.lock().unwrap()[0].args.clone();
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        // Both names Claude Code has given the delegation tool, after the flag.
        let at = args.iter().position(|a| a == "--disallowed-tools").unwrap();
        assert!(args[at + 1..].contains(&"Task".to_string()));
        assert!(args[at + 1..].contains(&"Agent".to_string()));
    }

    #[tokio::test]
    async fn adds_the_model_and_permission_mode_when_the_job_sets_them() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, calls) = fake(answered(0, r#"{"result":"ok"}"#, ""));
        let target = AgentJobTarget::ClaudeCode {
            cwd: dir.path().to_string_lossy().into_owned(),
            model: Some("sonnet".into()),
            permission_mode: Some("acceptEdits".into()),
        };
        runner(input(target, "go").await).await.unwrap();
        let args = calls.lock().unwrap()[0].args.clone();
        for expected in ["--model", "sonnet", "--permission-mode", "acceptEdits"] {
            assert!(args.contains(&expected.to_string()), "{expected}");
        }
    }

    #[tokio::test]
    async fn fails_the_run_when_the_process_exits_non_zero() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, _) = fake(answered(1, "", "not logged in"));
        let error = runner(input(target(dir.path()), "go").await)
            .await
            .unwrap_err();
        assert!(error.contains("not logged in"), "{error}");
    }

    #[tokio::test]
    async fn fails_the_run_when_the_output_reports_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (runner, _) = fake(answered(
            0,
            r#"{"result":"hit the turn limit","is_error":true}"#,
            "",
        ));
        let error = runner(input(target(dir.path()), "go").await)
            .await
            .unwrap_err();
        assert!(error.contains("hit the turn limit"), "{error}");
    }

    #[tokio::test]
    async fn refuses_to_start_in_a_directory_that_isnt_there() {
        let (runner, calls) = fake(answered(0, "{}", ""));
        let error = runner(input(target(std::path::Path::new("/definitely/not/here")), "go").await)
            .await
            .unwrap_err();
        assert!(error.contains("no such directory"), "{error}");
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refuses_a_relative_directory() {
        let (runner, calls) = fake(answered(0, "{}", ""));
        let error = runner(input(target(std::path::Path::new("dev/app")), "go").await)
            .await
            .unwrap_err();
        assert!(error.contains("absolute"), "{error}");
        assert!(calls.lock().unwrap().is_empty());
    }
}

// consolidate.ts: the window is claimed only once its summary exists.
mod consolidate {
    use chrono::{Local, TimeZone, Utc};
    use yarvis_server::features::events::{EventType, NewEvent, list_events, record_event};
    use yarvis_server::features::jobs::consolidate::jobs;
    use yarvis_server::features::jobs::scheduler::{JobTrigger, RunStatus, run_job};
    use yarvis_server::features::memory::MemoryKind;
    use yarvis_server::features::memory::embedder::choose_embedder;
    use yarvis_server::features::memory::store::{MemoryStore, MemoryWrite};

    use crate::common::features::Api;
    use crate::offload::yarvis_agent::use_fake_model;

    async fn log(api: &Api, kind: EventType) {
        record_event(api.db(), &NewEvent::new(kind)).await.unwrap();
    }

    async fn unprocessed(api: &Api) -> Vec<String> {
        let events = list_events(
            api.db(),
            &yarvis_server::features::events::ListEvents {
                unprocessed_only: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        events.into_iter().map(|e| e.kind).collect()
    }

    #[tokio::test]
    async fn leaves_a_small_window_but_consumes_its_own_bookkeeping_events() {
        let api = Api::new().await;
        log(&api, EventType::TaskCompleted).await;
        log(&api, EventType::TaskCompleted).await;
        log(&api, EventType::MemoryConsolidated).await;
        let outcome = run_job(&jobs()[0], &api.state, Utc::now(), JobTrigger::Manual)
            .await
            .unwrap();
        assert_eq!(outcome.status, RunStatus::Skipped);
        assert_eq!(
            unprocessed(&api).await,
            ["task.completed", "task.completed"]
        );
    }

    #[tokio::test]
    async fn leaves_the_window_unprocessed_when_the_summary_fails() {
        let api = Api::new().await;
        for _ in 0..3 {
            log(&api, EventType::TaskCompleted).await;
        }
        // No chat model is configured here, so the summarizer fails.
        let outcome = run_job(&jobs()[0], &api.state, Utc::now(), JobTrigger::Manual)
            .await
            .unwrap();
        assert_eq!(outcome.status, RunStatus::Error);
        assert_eq!(unprocessed(&api).await.len(), 3);
    }

    /// A session digested in the last few minutes.
    async fn session_summary(api: &Api, text: &str, last_active: chrono::DateTime<Utc>) {
        let embedder = choose_embedder(&api.state).await.unwrap();
        let write = MemoryWrite {
            kind: Some(MemoryKind::SessionSummary),
            valid_from: Some(last_active),
            ..Default::default()
        };
        MemoryStore::new(api.db().clone())
            .add(&embedder, text, write)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn rolls_a_session_into_the_day_it_ran_not_the_day_it_was_digested() {
        let api = Api::new().await;
        let now = Utc::now();
        let bodies = use_fake_model(&api, "medium", "A good day.").await;
        session_summary(&api, "OLD-WORK", now - chrono::Duration::days(30)).await;
        let rollup = jobs().remove(1);
        let run = || run_job(&rollup, &api.state, now, JobTrigger::Manual);
        assert_eq!(run().await.unwrap().status, RunStatus::Skipped);

        // Local noon yesterday, whatever the clock changes did.
        let yesterday = now.with_timezone(&Local).date_naive() - chrono::Days::new(1);
        let noon = yesterday.and_hms_opt(12, 0, 0).unwrap();
        let noon = Local.from_local_datetime(&noon).unwrap();
        session_summary(&api, "YESTERDAYS-WORK", noon.with_timezone(&Utc)).await;
        assert_eq!(run().await.unwrap().status, RunStatus::Ok);
        let sent = bodies.lock().unwrap()[0].to_string();
        assert!(sent.contains("YESTERDAYS-WORK") && !sent.contains("OLD-WORK"));
        // Stamped with when the session ran, not when it was digested.
        let ran = noon.with_timezone(&Utc).format("%Y-%m-%dT%H:%M");
        assert!(sent.contains(&format!("[session-summary {ran}")), "{sent}");
    }

    #[tokio::test]
    async fn skips_a_day_with_nothing_recorded() {
        let api = Api::new().await;
        let outcome = run_job(&jobs()[1], &api.state, Utc::now(), JobTrigger::Manual)
            .await
            .unwrap();
        assert_eq!(outcome.status, RunStatus::Skipped);
        assert!(outcome.detail.unwrap().starts_with("nothing recorded for "));
    }
}

// ccSessions.test.ts: the transcript sweep.
mod cc_sessions {
    use std::fs;

    use chrono::Utc;
    use serde_json::json;
    use uuid::Uuid;
    use yarvis_server::features::cc::cc_project_dir_for;
    use yarvis_server::features::jobs::cc_sessions::jobs;
    use yarvis_server::features::jobs::config::{JobConfigUpdate, save_job_config};
    use yarvis_server::features::jobs::scheduler::{JobTrigger, RunOutcome, RunStatus, run_job};
    use yarvis_server::features::workspaces::State;
    use yarvis_server::settings::SettingsStore;

    use crate::common::features::Api;
    use crate::offload::yarvis_agent::use_fake_model;

    const PROJECT_DIR: &str = "-Users-me-dev-app";

    /// One transcript line in Claude Code's JSONL shape.
    fn line(role: &str, text: &str) -> String {
        format!(
            "{}\n",
            json!({ "type": role, "message": { "role": role, "content": text } })
        )
    }

    struct Sweep {
        api: Api,
        dir: tempfile::TempDir,
    }

    impl Sweep {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let mut api = Api::new().await;
            api.state.settings = SettingsStore::new(dir.path().join("settings.json"));
            api.state.claude_home = dir.path().join("claude");
            fs::create_dir_all(dir.path().join("claude/projects").join(PROJECT_DIR)).unwrap();
            save_job_config(
                &api.state.settings,
                JobConfigUpdate {
                    cc_digest_enabled: true,
                    cc_digest_project_dirs: vec![PROJECT_DIR.into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            Self { api, dir }
        }

        fn write(&self, project: &str, session: &str, body: &str) {
            let folder = self.dir.path().join("claude/projects").join(project);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(format!("{session}.jsonl")), body).unwrap();
        }

        /// Allows every Yarvis workspace and no listed project.
        async fn all_workspaces(&mut self) {
            let root = self.dir.path().join("ws");
            fs::create_dir_all(&root).unwrap();
            self.api.state.workspaces = State::with_root(root);
            save_job_config(
                &self.api.state.settings,
                JobConfigUpdate {
                    cc_digest_enabled: true,
                    cc_digest_all_workspaces: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }

        async fn workspace(&self, slug: &str) -> Uuid {
            let root = self.api.state.workspaces.root().join(slug);
            sqlx::query_scalar(
                "INSERT INTO workspaces (name, slug, root_path) VALUES ($1, $1, $2) RETURNING id",
            )
            .bind(slug)
            .bind(root.to_str().unwrap())
            .fetch_one(self.api.db())
            .await
            .unwrap()
        }

        /// A session that ran in `folder` of the workspaces root, named by
        /// the path as Claude Code names it.
        fn write_in(&self, folder: &str, session: &str, text: &str) {
            let root = fs::canonicalize(self.api.state.workspaces.root()).unwrap();
            let cwd = root.join(folder).to_str().unwrap().to_string();
            let message = json!({ "role": "user", "content": text });
            let line = json!({ "type": "user", "cwd": cwd, "message": message });
            self.write(&cc_project_dir_for(&cwd), session, &format!("{line}\n"));
        }

        async fn run(&self) -> RunOutcome {
            run_job(&jobs()[0], &self.api.state, Utc::now(), JobTrigger::Manual)
                .await
                .unwrap()
        }

        async fn digested(&self) -> Vec<String> {
            sqlx::query_scalar("SELECT session_id FROM cc_session_digests ORDER BY session_id")
                .fetch_all(self.api.db())
                .await
                .unwrap()
        }
    }

    #[tokio::test]
    async fn records_an_abandoned_transcript_once_and_leaves_it_alone_next_time() {
        let sweep = Sweep::new().await;
        sweep.write(PROJECT_DIR, "session-a", &line("user", "never mind"));

        let first = sweep.run().await;
        assert_eq!(first.status, RunStatus::Ok);
        assert!(first.detail.unwrap().contains("skipped 1"));
        assert_eq!(sweep.digested().await.len(), 1);

        // The stored mtime must not be above the file's, or the "unchanged
        // since the last sweep" check never holds.
        let second = sweep.run().await;
        assert_eq!(second.status, RunStatus::Skipped);
        assert_eq!(second.detail.as_deref(), Some("no new sessions"));
        assert_eq!(sweep.digested().await.len(), 1);
    }

    #[tokio::test]
    async fn picks_a_session_back_up_once_it_has_grown() {
        let sweep = Sweep::new().await;
        sweep.write(PROJECT_DIR, "session-a", &line("user", "never mind"));
        sweep.run().await;
        // Resumed and extended: still short, so it takes the same cheap path,
        // but it has to be reconsidered rather than skipped. Pushed past the
        // stored stamp so a coarse filesystem clock can't hide the change.
        let path = sweep
            .dir
            .path()
            .join("claude/projects")
            .join(PROJECT_DIR)
            .join("session-a.jsonl");
        sweep.write(
            PROJECT_DIR,
            "session-a",
            &(line("user", "never mind") + &line("assistant", "picking back up")),
        );
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let again = sweep.run().await;
        assert_eq!(again.status, RunStatus::Ok);
        assert!(again.detail.unwrap().contains("skipped 1"));
    }

    #[tokio::test]
    async fn ignores_a_project_the_user_has_not_allowed() {
        let sweep = Sweep::new().await;
        sweep.write(
            "-Users-me-dev-secret",
            "session-b",
            &line("user", "client work"),
        );
        sweep.write(PROJECT_DIR, "session-a", &line("user", "never mind"));
        sweep.run().await;
        assert_eq!(sweep.digested().await, ["session-a"]);
    }

    #[tokio::test]
    async fn all_workspaces_covers_new_ones_and_nothing_outside_them() {
        let mut sweep = Sweep::new().await;
        sweep.all_workspaces().await;
        sweep.workspace("app").await;
        sweep.write_in("app", "in-root", "hi");
        sweep.write_in("app/repo", "in-repo", "hi");
        // Not a workspace, though Claude Code gives it the project name
        // `app/repo` has.
        sweep.write_in("app-repo", "same-name", "hi");
        sweep.write_in(".review/r1/pr", "review", "hi");
        sweep.write_in(".claude-tasks/t1", "task", "hi");
        sweep.write(PROJECT_DIR, "elsewhere", &line("user", "hi"));
        sweep.run().await;
        assert_eq!(sweep.digested().await, ["in-repo", "in-root"]);

        sweep.workspace("later").await;
        sweep.write_in("later", "new-workspace", "hi");
        sweep.run().await;
        assert_eq!(
            sweep.digested().await,
            ["in-repo", "in-root", "new-workspace"]
        );
    }

    #[tokio::test]
    async fn all_workspaces_leaves_out_ones_other_peoples_text_steers() {
        let mut sweep = Sweep::new().await;
        sweep.all_workspaces().await;
        let db = sweep.api.db();
        let repo: Uuid = sqlx::query_scalar(
            "INSERT INTO repos (owner, repo, name, clone_url, primary_clone_path)
             VALUES ('acme', 'app', 'app', 'https://github.com/acme/app.git', '/tmp/app')
             RETURNING id",
        )
        .fetch_one(db)
        .await
        .unwrap();
        // Known only by the row that names them.
        for (slug, insert) in [
            (
                "old-build",
                "WITH run AS (
                    INSERT INTO factory_runs
                        (repo_id, source_kind, source_number, source_title, source_body,
                         source_url, position)
                    VALUES ($1, 'github_issue', 7, 't', 'b', 'u', 1) RETURNING id)
                 INSERT INTO factory_steps (run_id, kind, status, workspace_id)
                 SELECT id, 'refine', 'done', $2 FROM run",
            ),
            (
                "old-revert",
                "INSERT INTO revert_investigations
                    (repo_id, original_number, original_title, original_url, revert_kind,
                     revert_ref, revert_title, revert_url, workspace_id)
                 VALUES ($1, 1, 't', 'u', 'pr', '2', 't', 'u', $2)",
            ),
        ] {
            let id = sweep.workspace(slug).await;
            sqlx::query(insert)
                .bind(repo)
                .bind(id)
                .execute(db)
                .await
                .unwrap();
            sweep.write_in(slug, slug, "hi");
        }
        for (slug, set) in [
            ("build", "factory_builder_isolation = 'locked'"),
            ("app-build", "factory_app_builder = true"),
            ("container", "code_in_container = true"),
            ("plan", "denied_tools = '{Bash}'"),
            // An archived build's folder name, taken again by a new workspace.
            ("reused", "factory_app_builder = true, status = 'archived'"),
        ] {
            let id = sweep.workspace(slug).await;
            let sql = format!("UPDATE workspaces SET {set} WHERE id = $1");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .execute(db)
                .await
                .unwrap();
            sweep.write_in(slug, slug, "hi");
        }
        sweep.workspace("reused").await;

        for (slug, existing_branch) in [
            ("pr-42-rename-the-api", true),
            // Named like one, but on a branch of its own.
            ("pr-7-notes", false),
            ("my-stack", true),
        ] {
            let id = sweep.workspace(slug).await;
            sqlx::query(
                "INSERT INTO workspace_repos
                   (workspace_id, repo_id, branch, existing_branch, base_branch, worktree_path)
                 VALUES ($1, $2, $3, $4, 'main', $3)",
            )
            .bind(id)
            .bind(repo)
            .bind(slug)
            .bind(existing_branch)
            .execute(db)
            .await
            .unwrap();
            sweep.write_in(slug, slug, "hi");
        }

        sweep.run().await;
        assert_eq!(sweep.digested().await, ["my-stack", "pr-7-notes"]);
    }

    #[tokio::test]
    async fn short_sessions_dont_use_up_the_nights_share() {
        let sweep = Sweep::new().await;
        for n in 0..30 {
            sweep.write(PROJECT_DIR, &format!("s{n}"), &line("user", "never mind"));
        }
        sweep.run().await;
        assert_eq!(sweep.digested().await.len(), 30);
    }

    #[tokio::test]
    async fn a_backlog_drains_from_both_ends_dated_by_when_each_session_ran() {
        let sweep = Sweep::new().await;
        use_fake_model(
            &sweep.api,
            "low",
            "WORK: Fixed it.\nFEEDBACK: Keep it short.",
        )
        .await;
        let first = Utc::now() - chrono::Duration::days(60);
        for n in 0..30 {
            let session = format!("s{n:02}");
            sweep.write(PROJECT_DIR, &session, &line("user", &"work ".repeat(100)));
            let path = sweep.dir.path().join("claude/projects").join(PROJECT_DIR);
            fs::File::options()
                .write(true)
                .open(path.join(format!("{session}.jsonl")))
                .unwrap()
                .set_modified((first + chrono::Duration::days(n)).into())
                .unwrap();
        }

        let outcome = sweep.run().await;
        assert!(outcome.detail.unwrap().contains("6 left for tomorrow"));
        let digested = sweep.digested().await;
        assert_eq!(digested.len(), 24);
        assert!(digested.contains(&"s00".into()) && digested.contains(&"s29".into()));
        assert!(
            !digested
                .iter()
                .any(|s| ("s12".."s18").contains(&s.as_str()))
        );
        for kind in ["session-summary", "agent-feedback"] {
            let oldest: chrono::DateTime<Utc> =
                sqlx::query_scalar("SELECT min(valid_from) FROM memories WHERE kind = $1")
                    .bind(kind)
                    .fetch_one(sweep.api.db())
                    .await
                    .unwrap();
            assert!((oldest - first).num_seconds().abs() < 5, "{kind} {oldest}");
        }

        sweep.run().await;
        assert_eq!(sweep.digested().await.len(), 30);
    }

    #[tokio::test]
    async fn an_offloaded_task_isnt_read_as_the_users_words() {
        let sweep = Sweep::new().await;
        let bodies = use_fake_model(&sweep.api, "low", "WORK: Fixed it.").await;
        let task = "A Claude Code session handed you this task through Yarvis, so the work stays \
                    out of its context.";
        let text = format!("{task}\n\n{}", "work ".repeat(100));
        sweep.write(PROJECT_DIR, "s", &line("user", &text));
        sweep.run().await;
        assert_eq!(sweep.digested().await, ["s"]);
        assert!(bodies.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_session_the_summarizer_had_nothing_to_say_about_isnt_retried() {
        let sweep = Sweep::new().await;
        use_fake_model(&sweep.api, "low", " ").await;
        sweep.write(PROJECT_DIR, "s", &line("user", &"work ".repeat(100)));
        sweep.run().await;
        assert_eq!(sweep.digested().await, ["s"]);
    }

    #[tokio::test]
    async fn reports_no_sessions_when_the_allowed_project_has_none() {
        let sweep = Sweep::new().await;
        let result = sweep.run().await;
        assert_eq!(result.status, RunStatus::Skipped);
        assert_eq!(result.detail.as_deref(), Some("no new sessions"));
    }

    #[tokio::test]
    async fn does_nothing_until_the_user_turns_it_on() {
        let sweep = Sweep::new().await;
        save_job_config(&sweep.api.state.settings, JobConfigUpdate::default())
            .await
            .unwrap();
        sweep.write(PROJECT_DIR, "session-a", &line("user", "never mind"));
        let result = sweep.run().await;
        assert_eq!(result.status, RunStatus::Skipped);
        assert!(sweep.digested().await.is_empty());
    }
}

// githubReviewSync.test.ts
pub(crate) mod github_review_sync {
    use std::sync::{Arc, Mutex};

    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use chrono::{DateTime, Utc};
    use serde_json::{Value, json};
    use yarvis_db::Timestamp;
    use yarvis_forge::github::{
        GithubClient, GithubConfig, GithubEndpoints, ReviewContribution, ReviewContributions,
        create_github_client, review_external_id,
    };
    use yarvis_forge::types::pr::ReviewerState;
    use yarvis_server::features::events::{
        EventType, ListEvents, NewEvent, list_events, record_event,
    };
    use yarvis_server::features::jobs::github_review_sync::{
        SyncWindow, next_cursor, record_review_contributions, sync_reviews, sync_reviews_since,
        sync_window,
    };

    use crate::common::features::Api;

    fn at(value: &str) -> DateTime<Utc> {
        value.parse().unwrap()
    }

    fn window() -> SyncWindow {
        SyncWindow {
            from: at("2026-10-01T00:00:00Z"),
            to: at("2026-10-02T00:00:00Z"),
        }
    }

    fn contribution() -> ReviewContribution {
        ReviewContribution {
            review_id: "R_1".into(),
            state: ReviewerState::Approved,
            submitted_at: "2026-10-01T12:00:00Z".into(),
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        }
    }

    async fn record(api: &Api, kind: EventType, pr: &str, when: &str, external_id: Option<&str>) {
        record_event(
            api.db(),
            &NewEvent {
                source: Some("github"),
                payload: Some(json!({ "ref": pr, "hasBody": false })),
                occurred_at: Some(Timestamp(at(when))),
                external_id,
                ..NewEvent::new(kind)
            },
        )
        .await
        .unwrap();
    }

    /// An approval the app logged without a review id, as older builds did.
    async fn id_less_approval(api: &Api, when: &str, pr: &str) {
        record(api, EventType::PrApproved, pr, when, None).await;
    }

    async fn all_events(api: &Api) -> Vec<yarvis_server::features::events::EventRow> {
        list_events(
            api.db(),
            &ListEvents {
                oldest_first: true,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    async fn added(api: &Api, contributions: &[ReviewContribution]) -> usize {
        record_review_contributions(api.db(), contributions, window())
            .await
            .unwrap()
    }

    // recording synced reviews

    #[tokio::test]
    async fn logs_approvals_and_change_requests_at_their_submit_time_and_nothing_else() {
        let api = Api::new().await;
        let n = added(
            &api,
            &[
                contribution(),
                ReviewContribution {
                    review_id: "R_2".into(),
                    state: ReviewerState::ChangesRequested,
                    number: 8,
                    ..contribution()
                },
                ReviewContribution {
                    review_id: "R_3".into(),
                    state: ReviewerState::Commented,
                    number: 9,
                    ..contribution()
                },
            ],
        )
        .await;
        assert_eq!(n, 2);
        let rows = all_events(&api).await;
        let seen: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r.kind.clone(),
                    r.source.clone().unwrap(),
                    r.payload.clone().unwrap(),
                    r.external_id.clone().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "pr.approved".to_string(),
                    "github-sync".to_string(),
                    json!({ "ref": "gh:o/r/7" }),
                    review_external_id("R_1")
                ),
                (
                    "pr.changes_requested".to_string(),
                    "github-sync".to_string(),
                    json!({ "ref": "gh:o/r/8" }),
                    review_external_id("R_2")
                ),
            ]
        );
        assert_eq!(rows[0].occurred_at.0, at("2026-10-01T12:00:00Z"));
    }

    #[tokio::test]
    async fn skips_a_review_the_app_already_logged_with_its_id() {
        let api = Api::new().await;
        let id = review_external_id("R_1");
        record(
            &api,
            EventType::PrApproved,
            "gh:o/r/7",
            "2026-10-01T12:00:00Z",
            Some(&id),
        )
        .await;
        assert_eq!(added(&api, &[contribution()]).await, 0);
        assert_eq!(all_events(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn treats_an_in_app_event_with_no_id_a_few_minutes_from_the_review_as_that_review() {
        let api = Api::new().await;
        id_less_approval(&api, "2026-10-01T12:02:00Z", "gh:o/r/7").await;
        assert_eq!(added(&api, &[contribution()]).await, 0);
        assert_eq!(all_events(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn matches_an_event_logged_just_before_the_window_starts() {
        let api = Api::new().await;
        id_less_approval(&api, "2026-09-30T23:58:00Z", "gh:o/r/7").await;
        let review = ReviewContribution {
            submitted_at: "2026-10-01T00:01:00Z".into(),
            ..contribution()
        };
        assert_eq!(added(&api, &[review]).await, 0);
    }

    #[tokio::test]
    async fn only_matches_the_same_verdict_on_the_same_pr() {
        let api = Api::new().await;
        id_less_approval(&api, "2026-10-01T12:00:00Z", "gh:o/r/8").await;
        record(
            &api,
            EventType::PrChangesRequested,
            "gh:o/r/7",
            "2026-10-01T12:00:00Z",
            None,
        )
        .await;
        assert_eq!(added(&api, &[contribution()]).await, 1);
    }

    #[tokio::test]
    async fn lets_one_event_stand_for_one_review_only() {
        let api = Api::new().await;
        id_less_approval(&api, "2026-10-01T12:00:00Z", "gh:o/r/7").await;
        let second = ReviewContribution {
            review_id: "R_2".into(),
            submitted_at: "2026-10-01T12:01:00Z".into(),
            ..contribution()
        };
        assert_eq!(added(&api, &[contribution(), second]).await, 1);
    }

    #[tokio::test]
    async fn doesnt_let_a_different_reviews_keyed_event_stand_in_for_this_one() {
        let api = Api::new().await;
        let id = review_external_id("R_0");
        record(
            &api,
            EventType::PrApproved,
            "gh:o/r/7",
            "2026-10-01T12:00:00Z",
            Some(&id),
        )
        .await;
        assert_eq!(added(&api, &[contribution()]).await, 1);
    }

    #[tokio::test]
    async fn still_logs_a_second_approval_of_the_same_pr_given_well_after_the_first() {
        let api = Api::new().await;
        id_less_approval(&api, "2026-10-01T09:00:00Z", "gh:o/r/7").await;
        assert_eq!(added(&api, &[contribution()]).await, 1);
    }

    #[tokio::test]
    async fn is_safe_to_run_over_the_same_window_twice() {
        let api = Api::new().await;
        added(&api, &[contribution()]).await;
        assert_eq!(added(&api, &[contribution()]).await, 0);
        assert_eq!(all_events(&api).await.len(), 1);
    }

    // the sync window

    fn now() -> DateTime<Utc> {
        at("2026-10-05T12:00:00Z")
    }

    #[test]
    fn backfills_two_weeks_without_a_cursor_or_with_one_it_cant_read() {
        let backfill = SyncWindow {
            from: at("2026-09-21T12:00:00Z"),
            to: now(),
        };
        assert_eq!(sync_window(None, now()), backfill);
        assert_eq!(
            sync_window(Some(&json!({ "nextFrom": "not a date" })), now()),
            backfill
        );
    }

    #[test]
    fn starts_where_the_cursor_says() {
        assert_eq!(
            sync_window(Some(&json!({ "nextFrom": "2026-10-04T11:30:00Z" })), now()).from,
            at("2026-10-04T11:30:00Z")
        );
    }

    #[test]
    fn never_reaches_back_further_than_github_allows() {
        assert_eq!(
            sync_window(Some(&json!({ "nextFrom": "2024-01-01T00:00:00Z" })), now()).from,
            at("2025-10-06T12:00:00Z")
        );
    }

    #[test]
    fn re_reads_a_day_next_time_for_contributions_github_lists_late() {
        let read = ReviewContributions {
            contributions: vec![contribution()],
            truncated: false,
            restricted_count: 0,
        };
        let window = SyncWindow {
            from: window().from,
            to: now(),
        };
        assert_eq!(
            next_cursor(window, &read),
            json!({ "nextFrom": "2026-10-04T12:00:00.000Z" })
        );
    }

    #[test]
    fn carries_on_from_the_last_review_read_when_the_page_cap_cut_the_read_short() {
        let read = ReviewContributions {
            contributions: vec![ReviewContribution {
                submitted_at: "2026-10-01T08:00:00Z".into(),
                ..contribution()
            }],
            truncated: true,
            restricted_count: 0,
        };
        let window = SyncWindow {
            from: window().from,
            to: now(),
        };
        assert_eq!(
            next_cursor(window, &read),
            json!({ "nextFrom": "2026-10-01T08:00:00Z" })
        );
    }

    // the sync job

    pub(crate) type Sent = Arc<Mutex<Vec<Value>>>;

    /// A GitHub client whose GraphQL endpoint answers `status` and `body`,
    /// recording the variables each query sent.
    pub(crate) async fn fake_github(status: u16, body: Value) -> (GithubClient, Sent) {
        let sent: Sent = Arc::default();
        let recorded = sent.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let (recorded, body) = (recorded.clone(), body.clone());
            async move {
                let bytes = axum::body::to_bytes(request.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let query: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                recorded.lock().unwrap().push(query["variables"].clone());
                (
                    StatusCode::from_u16(status).unwrap(),
                    [("content-type", "application/json")],
                    body.to_string(),
                )
                    .into_response()
            }
        });
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let endpoints = GithubEndpoints::loopback(&base, &format!("{base}/graphql")).unwrap();
        (
            create_github_client(&GithubConfig::new(endpoints), "t"),
            sent,
        )
    }

    fn node(id: &str, state: &str) -> Value {
        json!({
            "occurredAt": "2026-10-05T11:00:00Z",
            "pullRequestReview": { "id": id, "state": state, "submittedAt": "2026-10-05T11:00:00Z" },
            "pullRequest": { "number": 7, "repository": { "name": "r", "owner": { "login": "o" } } },
        })
    }

    pub(crate) fn answer(nodes: Vec<Value>) -> Value {
        json!({
            "data": {
                "viewer": {
                    "contributionsCollection": {
                        "restrictedContributionsCount": 0,
                        "pullRequestReviewContributions": {
                            "pageInfo": { "hasNextPage": false },
                            "nodes": nodes,
                        },
                    },
                },
            },
        })
    }

    #[tokio::test]
    async fn logs_new_verdicts_and_moves_the_cursor_then_finds_nothing_on_a_second_pass() {
        let api = Api::new().await;
        let (client, sent) = fake_github(
            200,
            answer(vec![node("R_1", "APPROVED"), node("R_2", "COMMENTED")]),
        )
        .await;
        let first = sync_reviews(api.db(), &client, None, now()).await.unwrap();
        assert!(!first.skipped);
        assert_eq!(
            first.cursor,
            Some(json!({ "nextFrom": "2026-10-04T12:00:00.000Z" }))
        );
        {
            let sent = sent.lock().unwrap();
            assert_eq!(
                at(sent[0]["from"].as_str().unwrap()),
                at("2026-09-21T12:00:00Z")
            );
            assert_eq!(at(sent[0]["to"].as_str().unwrap()), now());
        }
        let ids: Vec<_> = all_events(&api)
            .await
            .into_iter()
            .map(|e| e.external_id.unwrap())
            .collect();
        assert_eq!(ids, [review_external_id("R_1")]);

        let second = sync_reviews(api.db(), &client, first.cursor.as_ref(), now())
            .await
            .unwrap();
        assert_eq!(
            at(sent.lock().unwrap()[1]["from"].as_str().unwrap()),
            at("2026-10-04T12:00:00Z")
        );
        assert!(second.skipped);
        assert_eq!(second.cursor, first.cursor);
    }

    #[tokio::test]
    async fn a_read_since_a_date_carries_on_past_the_page_cap_or_says_it_cant() {
        let api = Api::new().await;
        let mut capped = answer(vec![node("R_1", "APPROVED")]);
        capped["data"]["viewer"]["contributionsCollection"]["pullRequestReviewContributions"]["pageInfo"] =
            json!({ "hasNextPage": true, "endCursor": "c" });
        let (client, sent) = fake_github(200, capped).await;
        let from = at("2026-10-01T00:00:00Z");
        let error = sync_reviews_since(api.db(), &client, from, now())
            .await
            .unwrap_err();
        assert!(error.contains("didn't move on"), "{error}");
        let last = sent.lock().unwrap().last().unwrap().clone();
        assert_eq!(
            at(last["from"].as_str().unwrap()),
            at("2026-10-05T11:00:00Z")
        );
        assert_eq!(all_events(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn errors_when_github_does_so_the_scheduler_keeps_the_old_cursor() {
        let api = Api::new().await;
        let (client, _) = fake_github(502, json!({})).await;
        let cursor = json!({ "nextFrom": "2026-10-04T00:00:00Z" });
        let error = sync_reviews(api.db(), &client, Some(&cursor), now())
            .await
            .unwrap_err();
        assert!(error.contains("502"), "{error}");
    }
}
