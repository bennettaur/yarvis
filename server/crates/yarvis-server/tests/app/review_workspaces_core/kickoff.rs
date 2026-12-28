//! Starting a PR's verification report from outside its workspace, and the
//! verification queue. The tests call the kickoff and queue directly; the tools
//! are tested with `pr::start_review_tools`.
//!
//! The fake `claude` holds each run open until the test writes `release`
//! into its folder, then answers with the section's part of [`report`].

use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;
use yarvis_server::features::agent_runs::service::RunDeps;
use yarvis_server::features::core::HarnessRunEnv;
use yarvis_server::features::pr::models::{
    RunChoice, SecondOpinionConfig, VerificationModel, VerificationRunConfig,
};
use yarvis_server::features::pr::tickets::{LinkedTickets, TicketedPr};
use yarvis_server::features::pr::types::{PrDetail, PrRef};
use yarvis_server::features::review_workspaces::fake_agents::{
    print_agent_answer, write_agent_answers,
};
use yarvis_server::features::review_workspaces::kickoff::{
    KickoffDeps, KickoffOptions, KickoffResult, KickoffTiming, kick_off_verification,
    kick_off_verification_with,
};
use yarvis_server::features::review_workspaces::queue::{
    QueueItemState, VerificationQueue, cancel_verification_queue, get_verification_queue,
    start_verification_queue,
};
use yarvis_server::features::review_workspaces::verification::run::VerificationDeps;
use yarvis_server::features::review_workspaces::verification::{
    REPORT_SECTIONS, ReportSection, default_sections,
};

use super::{Env, github};

/// The one executable the fakes link to. On macOS the first exec of a freshly
/// written executable waits on a security scan, so every fake is a symlink to
/// this dispatcher, which runs `<fake>.sh` with `/bin/sh`.
pub(crate) static DISPATCHER: LazyLock<PathBuf> = LazyLock::new(|| {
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

fn report() -> Value {
    let pass = json!({ "status": "pass", "findings": [] });
    json!({
        "summary": "A small change.",
        "mustRead": [],
        "changeMap": { "intent": "A small change.", "themes": [] },
        "claims": { "items": [], "gaps": [] },
        "risk": { "level": "low", "clientImpact": "None.", "mitigations": [], "concerns": [] },
        "tests": pass,
        "complexity": pass,
        "performance": pass,
        "comments": pass,
        "malice": pass,
        "security": pass,
        "rollout": pass,
        "externalServices": pass,
        "observability": pass,
        "bugs": pass,
        "improvements": pass,
        "quality": pass,
        "secondOpinion": { "status": "pass", "findings": [], "verdicts": [] },
        "approach": { "rating": "no-simpler", "reason": "Fits.", "alternative": "" },
    })
}

struct FakeVerification {
    program: Mutex<String>,
    settings_fail: AtomicBool,
    second_opinion: AtomicBool,
    /// Its own, so a fake a test leaves running can't hold another test's slot.
    slots: Arc<Semaphore>,
}

#[async_trait]
impl VerificationDeps for FakeVerification {
    async fn load_detail(&self, _pr_ref: &PrRef) -> Result<PrDetail, String> {
        serde_json::from_value(json!({
            "number": 1, "title": "Feature work", "body": "", "state": "open", "draft": false,
            "author": "octocat", "baseRef": "main", "headRef": "feature", "fromFork": true,
            "headSha": "", "additions": 0, "deletions": 0, "mergeable": "UNKNOWN",
            "hasConflicts": false, "mergeMethods": [], "autoMergeEnabled": false,
            "canEnableAutoMerge": false, "canDisableAutoMerge": false, "checks": [],
            "reviewThreads": [], "reviewers": [],
        }))
        .map_err(|e| e.to_string())
    }

    async fn load_tickets(
        &self,
        _pr_ref: &PrRef,
        _pr: &TicketedPr,
        _named: &[String],
    ) -> Result<LinkedTickets, String> {
        Ok(LinkedTickets {
            tickets: Vec::new(),
            notes: Vec::new(),
        })
    }

    async fn settings(&self) -> Result<VerificationRunConfig, String> {
        if self.settings_fail.load(Ordering::SeqCst) {
            return Err("settings unreadable".into());
        }
        let haiku = RunChoice {
            model: Some(VerificationModel::Haiku),
            effort: None,
        };
        Ok(VerificationRunConfig {
            max_budget_usd: None,
            sections: REPORT_SECTIONS
                .iter()
                .map(|s| (section_name(*s), haiku))
                .collect(),
            harness: None,
            harness_models: Default::default(),
            second_opinion: SecondOpinionConfig {
                enabled: self.second_opinion.load(Ordering::SeqCst),
                harness: None,
            },
            start_on_link: true,
        })
    }

    async fn harness_run_env(&self, _harness: &str) -> Result<HarnessRunEnv, String> {
        Err("no harnesses in tests".into())
    }

    fn run_deps(&self) -> RunDeps {
        RunDeps {
            program: Some(self.program.lock().unwrap().clone()),
            instance: Some("test".into()),
            slots: Some(self.slots.clone()),
            ..RunDeps::default()
        }
    }
}

fn section_name(section: ReportSection) -> String {
    serde_json::to_value(section)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

/// [`Env`] with verification runs on a fake `claude`, the PR's repo
/// registered, and checkouts polled every 25ms.
struct KickoffEnv {
    env: Env,
    fake: tempfile::TempDir,
    verification: Arc<FakeVerification>,
}

impl KickoffEnv {
    async fn new() -> Self {
        let mut env = Env::new().await;
        let fake = tempfile::Builder::new()
            .prefix("yarvis-kickoff-fake-")
            .tempdir()
            .unwrap();
        write_agent_answers(fake.path(), &report()).unwrap();
        let dir = fake.path().display().to_string();
        let held = format!(
            "input=$(cat)\nwhile [ -d \"{dir}\" ] && [ ! -f \"{dir}/release\" ]; do sleep 0.02; done\n{}",
            print_agent_answer(fake.path())
        );
        let program = fake_claude(fake.path(), "claude", &held);
        let verification = Arc::new(FakeVerification {
            program: Mutex::new(program),
            settings_fail: AtomicBool::new(false),
            second_opinion: AtomicBool::new(false),
            slots: Arc::new(Semaphore::new(12)),
        });
        let state = std::mem::take(&mut env.api.state.review_workspaces);
        env.api.state.review_workspaces = state
            .with_verification_deps(verification.clone())
            .with_kickoff_timing(KickoffTiming {
                poll: Duration::from_millis(25),
                ..KickoffTiming::default()
            });
        sqlx::query(
            "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path) \
             VALUES ('r', 'o', 'r', 'https://github.com/o/r.git', '/nonexistent')",
        )
        .execute(env.api.db())
        .await
        .unwrap();
        Self {
            env,
            fake,
            verification,
        }
    }

    fn fake_program(&self, name: &str, body: &str) -> String {
        fake_claude(self.fake.path(), name, body)
    }

    fn release(&self) {
        std::fs::write(self.fake.path().join("release"), "").unwrap();
    }

    async fn kick(&self, options: KickoffOptions) -> KickoffResult {
        kick_off_verification(&self.env.api.state, &github(1), options)
            .await
            .unwrap()
    }

    async fn attention(&self) -> Vec<(String, String, Option<String>, Option<Value>)> {
        sqlx::query_as(
            "SELECT kind::text, title, body, nav_target FROM attention_items ORDER BY seq",
        )
        .fetch_all(self.env.api.db())
        .await
        .unwrap()
    }

    async fn clear_attention(&self) {
        sqlx::query("DELETE FROM attention_items")
            .execute(self.env.api.db())
            .await
            .unwrap();
    }

    /// The PR is large, so the go-ahead bell is the first sign its checkout
    /// finished.
    async fn go_ahead_rung(&self) -> bool {
        self.attention()
            .await
            .iter()
            .any(|(_, title, _, _)| title.contains("go-ahead"))
    }

    async fn wait_for_go_ahead(&self) {
        let env = &self.env;
        env.until("the go-ahead notice", || self.go_ahead_rung())
            .await;
    }

    async fn rung(&self, title: &str) -> bool {
        self.attention().await.iter().any(|(_, t, _, _)| t == title)
    }

    async fn runs(&self) -> Vec<(Uuid, String, Value)> {
        sqlx::query_as("SELECT id, status, meta FROM agent_runs ORDER BY started_at")
            .fetch_all(self.env.api.db())
            .await
            .unwrap()
    }

    async fn runs_settled(&self) -> bool {
        self.runs()
            .await
            .iter()
            .all(|(_, status, _)| status != "running")
    }

    async fn count(&self, query: &'static str) -> i64 {
        let (n,): (i64,) = sqlx::query_as(query)
            .fetch_one(self.env.api.db())
            .await
            .unwrap();
        n
    }

    /// Lets every held run end and waits out the background work, so none of
    /// it outlives the test.
    async fn finish(self) {
        self.release();
        self.env
            .api
            .state
            .review_workspaces
            .kickoffs
            .settled()
            .await;
        let env = &self.env;
        env.until("the runs to end", || self.runs_settled()).await;
    }
}

/// An executable standing in for `claude` that runs `body` as a shell script.
pub(crate) fn fake_claude(dir: &std::path::Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(dir.join(format!("{name}.sh")), format!("{body}\n")).unwrap();
    std::os::unix::fs::symlink(&*DISPATCHER, &path).unwrap();
    path.to_string_lossy().into_owned()
}

fn ran(result: &KickoffResult) -> &yarvis_server::features::review_workspaces::kickoff::Ran {
    match result {
        KickoffResult::Started(ran)
        | KickoffResult::AlreadyRunning(ran)
        | KickoffResult::Exists(ran) => ran,
        other => panic!("expected runs, got {other:?}"),
    }
}

fn confirmed(sections: Option<Vec<ReportSection>>) -> KickoffOptions {
    KickoffOptions {
        confirmed: true,
        sections,
        ..KickoffOptions::default()
    }
}

#[tokio::test]
async fn creates_a_review_workspace_waits_for_its_checkout_and_asks_before_a_large_pr() {
    let k = KickoffEnv::new().await;
    let first = k.kick(KickoffOptions::default()).await;
    let KickoffResult::WaitingForCheckout {
        workspace_id,
        pr_id,
        created_workspace: true,
    } = first
    else {
        panic!("expected a wait, got {first:?}");
    };

    // The test remote's PR is past the large-PR line, so the background start
    // asks for a go-ahead rather than spending on it.
    k.wait_for_go_ahead().await;
    let notices = k.attention().await;
    let (_, _, body, nav) = &notices[0];
    assert_eq!(
        nav.as_ref().unwrap(),
        &json!({
            "type": "review-workspace",
            "workspaceId": workspace_id,
            "prId": pr_id,
            "tab": "verification",
        })
    );
    let body = body.as_deref().unwrap();
    assert!(body.starts_with("Feature work:"), "{body}");
    assert!(body.contains("It's a large PR"), "{body}");
    let (name,): (String,) = sqlx::query_as("SELECT name FROM review_workspaces")
        .fetch_one(k.env.api.db())
        .await
        .unwrap();
    assert_eq!(name, "r#1");
    assert_eq!(k.count("SELECT count(*) FROM agent_runs").await, 0);

    // Asking again finds the same workspace instead of making a second one.
    let again = serde_json::to_value(k.kick(KickoffOptions::default()).await).unwrap();
    assert_eq!(again["status"], "needs-confirmation");
    assert_eq!(again["reason"], "large");
    assert_eq!(again["workspaceId"], json!(workspace_id));
    assert_eq!(again["prId"], json!(pr_id));
    assert_eq!(again["size"]["large"], true);
    // Counts only: the file lists name paths the PR's author chose.
    assert!(again["size"].get("binary").is_none());
    assert!(again["size"].get("skimmed").is_none());
    // No budget is set, so there is none to quote.
    assert!(again["size"].get("budgetUsd").is_none());
    assert!(!body.contains("budget"), "{body}");
    k.finish().await;
}

#[tokio::test]
async fn asks_before_a_pr_whose_size_couldnt_be_worked_out() {
    let k = KickoffEnv::new().await;
    k.verification.settings_fail.store(true, Ordering::SeqCst);
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    let notices = k.attention().await;
    assert!(
        notices[0]
            .2
            .as_deref()
            .unwrap()
            .contains("Its size couldn't be worked out")
    );
    let again = serde_json::to_value(k.kick(KickoffOptions::default()).await).unwrap();
    assert_eq!(
        (&again["status"], &again["reason"], &again["size"]),
        (
            &json!("needs-confirmation"),
            &json!("unsized"),
            &Value::Null
        )
    );
    k.finish().await;
}

#[tokio::test]
async fn starts_once_confirmed_joins_the_running_checks_and_rings_the_bell_when_they_all_end() {
    let k = KickoffEnv::new().await;
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    k.clear_attention().await;

    let defaults = default_sections();
    let started = k.kick(confirmed(None)).await;
    assert!(matches!(started, KickoffResult::Started(_)), "{started:?}");
    let first = ran(&started).clone();
    // One run per default section.
    assert_eq!(first.run_ids.len(), defaults.len());
    assert_eq!(first.sections.started, defaults);
    assert!(first.sections.running.is_empty());

    // Confirming again doesn't start a second run of any of them.
    let joined = k.kick(confirmed(None)).await;
    assert!(
        matches!(joined, KickoffResult::AlreadyRunning(_)),
        "{joined:?}"
    );
    let joined = ran(&joined);
    // The rollout check found nothing to judge, so it had already ended and is
    // listed after the running ones. External services runs: the PR is from a fork.
    let (ended, running): (Vec<_>, Vec<_>) =
        std::iter::zip(defaults.clone(), first.run_ids.clone())
            .partition(|(section, _)| *section == ReportSection::Rollout);
    let ids: Vec<_> = running.iter().chain(&ended).map(|(_, id)| *id).collect();
    let sections: Vec<_> = running.iter().map(|(section, _)| *section).collect();
    assert_eq!(joined.run_ids, ids);
    assert_eq!(joined.sections.running, sections);
    assert_eq!(joined.sections.current, [ReportSection::Rollout]);
    assert!(joined.sections.started.is_empty());

    k.release();
    let env = &k.env;
    env.until("the ready notice", || k.rung("Verification report ready"))
        .await;
    let runs = k.runs().await;
    assert_eq!(runs.len(), defaults.len());
    assert!(runs.iter().all(|(_, status, _)| status == "succeeded"));
    // One notice once every run has ended, though the report was asked for twice.
    let ready = k
        .attention()
        .await
        .into_iter()
        .filter(|(_, title, _, _)| title == "Verification report ready")
        .count();
    assert_eq!(ready, 1);

    // A report for the current head is kept unless a re-run is asked for.
    let exists = k.kick(confirmed(None)).await;
    assert!(matches!(exists, KickoffResult::Exists(_)), "{exists:?}");
    assert_eq!(ran(&exists).sections.current, defaults);
    assert_eq!(ran(&exists).run_ids.len(), first.run_ids.len());

    // Asking for a current section and a new one starts only the new one.
    let more = k
        .kick(confirmed(Some(vec![
            ReportSection::Tests,
            ReportSection::Flow,
        ])))
        .await;
    assert!(matches!(more, KickoffResult::Started(_)), "{more:?}");
    assert_eq!(ran(&more).sections.started, vec![ReportSection::Flow]);
    assert_eq!(ran(&more).sections.current, vec![ReportSection::Tests]);
    env.until("the flow run", || async {
        let runs = k.runs().await;
        runs.len() == defaults.len() + 1 && runs.iter().all(|(_, s, _)| s != "running")
    })
    .await;

    // A re-run starts a section even with a current result.
    let again = k
        .kick(KickoffOptions {
            rerun: true,
            ..confirmed(Some(vec![ReportSection::Tests]))
        })
        .await;
    assert!(matches!(again, KickoffResult::Started(_)), "{again:?}");
    assert_eq!(ran(&again).sections.started, vec![ReportSection::Tests]);
    assert!(ran(&again).sections.current.is_empty());
    k.finish().await;
}

#[tokio::test]
async fn a_second_opinion_is_refused_while_off_and_follows_a_check_it_judges_before_the_bell() {
    let k = KickoffEnv::new().await;
    k.release();
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    let second = || confirmed(Some(vec![ReportSection::SecondOpinion]));

    let both = k
        .kick(confirmed(Some(vec![
            ReportSection::Tests,
            ReportSection::SecondOpinion,
        ])))
        .await;
    assert_eq!(ran(&both).sections.started, vec![ReportSection::Tests]);
    assert_eq!(
        ran(&both).sections.failed,
        vec![ReportSection::SecondOpinion]
    );
    let settled = || k.runs_settled();
    let kickoffs = &k.env.api.state.review_workspaces.kickoffs;
    kickoffs.settled().await;

    k.verification.second_opinion.store(true, Ordering::SeqCst);
    let first = k.kick(second()).await;
    assert!(matches!(first, KickoffResult::Started(_)), "{first:?}");
    k.env.until("the second opinion", settled).await;
    let kept = k.kick(second()).await;
    assert!(matches!(kept, KickoffResult::Exists(_)), "{kept:?}");

    k.kick(KickoffOptions {
        rerun: true,
        ..confirmed(Some(vec![ReportSection::Tests]))
    })
    .await;
    kickoffs.settled().await;
    let runs = k.runs().await;
    let sections: Vec<&Value> = runs.iter().map(|r| &r.2["sections"][0]).collect();
    assert_eq!(
        sections,
        ["tests", "secondOpinion", "tests", "secondOpinion"]
    );
    let (bell_was_last,): (bool,) = sqlx::query_as(
        "SELECT bool_and(coalesce(finished_at <= (SELECT max(created_at) FROM attention_items), \
         false)) FROM agent_runs",
    )
    .fetch_one(k.env.api.db())
    .await
    .unwrap();
    assert!(bell_was_last);
    let kept = k.kick(second()).await;
    assert!(matches!(kept, KickoffResult::Exists(_)), "{kept:?}");
    k.finish().await;
}

#[tokio::test]
async fn asks_before_cloning_a_repo_the_user_never_registered_then_still_asks_about_cost() {
    let k = KickoffEnv::new().await;
    sqlx::query("DELETE FROM repos")
        .execute(k.env.api.db())
        .await
        .unwrap();
    let asked = serde_json::to_value(k.kick(KickoffOptions::default()).await).unwrap();
    assert_eq!(
        asked,
        json!({
            "status": "needs-confirmation",
            "reason": "unregistered-repo",
            "workspaceId": null,
            "prId": null,
            "size": null,
        })
    );
    assert_eq!(k.count("SELECT count(*) FROM review_workspaces").await, 0);

    let yes = k.kick(confirmed(None)).await;
    assert!(
        matches!(
            yes,
            KickoffResult::WaitingForCheckout {
                created_workspace: true,
                ..
            }
        ),
        "{yes:?}"
    );
    // The yes was to the repo. Nobody has seen this large PR's cost, so the
    // clone finishing asks again rather than starting.
    k.wait_for_go_ahead().await;
    assert_eq!(k.count("SELECT count(*) FROM agent_runs").await, 0);
    k.finish().await;
}

#[tokio::test]
async fn runs_every_check_on_the_model_and_effort_the_assistant_named() {
    let k = KickoffEnv::new().await;
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    let choice: RunChoice =
        serde_json::from_value(json!({ "model": "opus", "effort": "max" })).unwrap();
    let started = k
        .kick(KickoffOptions {
            choice,
            ..confirmed(Some(vec![ReportSection::Tests]))
        })
        .await;
    assert!(matches!(started, KickoffResult::Started(_)), "{started:?}");
    let runs = k.runs().await;
    assert_eq!(
        (&runs[0].2["model"], &runs[0].2["effort"]),
        (&json!("opus"), &json!("max"))
    );
    k.finish().await;
}

#[tokio::test]
async fn rings_an_error_bell_without_the_runs_own_error_when_the_report_fails() {
    let k = KickoffEnv::new().await;
    let dir = k.fake.path().display().to_string();
    let failing = k.fake_program(
        "claude-fails",
        &format!(
            "cat > /dev/null\nwhile [ -d \"{dir}\" ] && [ ! -f \"{dir}/release\" ]; do sleep 0.02; done\necho \"agent blew up reading the PR\" >&2\nexit 1"
        ),
    );
    *k.verification.program.lock().unwrap() = failing;
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    k.clear_attention().await;

    let started = k.kick(confirmed(None)).await;
    assert!(matches!(started, KickoffResult::Started(_)), "{started:?}");
    k.release();
    let env = &k.env;
    env.until("the failure notice", || {
        k.rung("Verification report failed")
    })
    .await;
    let items = k.attention().await;
    assert_eq!(items.len(), 1);
    let (kind, title, body, _) = &items[0];
    assert_eq!(
        (kind.as_str(), title.as_str()),
        ("error", "Verification report failed")
    );
    assert!(!body.as_deref().unwrap().contains("blew up"));
    k.finish().await;
}

#[tokio::test]
async fn rings_one_error_bell_not_ready_when_one_check_of_several_fails() {
    let k = KickoffEnv::new().await;
    let dir = k.fake.path().display().to_string();
    // Fails only the run writing the test-quality section.
    let program = k.fake_program(
        "claude-tests-fail",
        &format!(
            "input=$(cat)\nwhile [ -d \"{dir}\" ] && [ ! -f \"{dir}/release\" ]; do sleep 0.02; done\ncase \"$*\" in *\"yarvis-review:test-reviewer\"*) echo \"tests agent blew up\" >&2; exit 1;; esac\n{}",
            print_agent_answer(k.fake.path())
        ),
    );
    *k.verification.program.lock().unwrap() = program;
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    k.clear_attention().await;

    let started = k.kick(confirmed(None)).await;
    assert!(matches!(started, KickoffResult::Started(_)), "{started:?}");
    k.release();
    let env = &k.env;
    env.until("the failure notice", || {
        k.rung("Verification report failed")
    })
    .await;
    let items = k.attention().await;
    assert_eq!(items.len(), 1, "{items:?}");
    let expected = format!("1 of the {} checks failed", default_sections().len());
    assert!(items[0].2.as_deref().unwrap().contains(&expected));
    let failed = k
        .runs()
        .await
        .iter()
        .filter(|(_, status, _)| status == "failed")
        .count();
    assert_eq!(failed, 1);
    k.finish().await;
}

#[tokio::test]
async fn a_report_whose_checks_read_nothing_new_is_kept_and_rings_no_bell() {
    let k = KickoffEnv::new().await;
    k.release();
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    use ReportSection::{ChangeMap, Summary};
    let both = || confirmed(Some(vec![Summary, ChangeMap]));
    k.kick(both()).await;
    let kickoffs = &k.env.api.state.review_workspaces.kickoffs;
    kickoffs.settled().await;
    k.clear_attention().await;

    let head = k.env.remote.merge_main_into_pr("guide.md", "# Guide\n");
    let (ws, pr): (Uuid, Uuid) =
        sqlx::query_as("SELECT workspace_id, id FROM review_workspace_prs")
            .fetch_one(k.env.api.db())
            .await
            .unwrap();
    k.env
        .call("POST", &format!("/{ws}/prs/{pr}/refresh"), None)
        .await;
    let moved = || async {
        let row = k.env.pr_row(&pr.to_string()).await;
        row["headSha"] == json!(head) && row["worktreeStatus"] == "ready"
    };
    k.env.until("the refresh", moved).await;

    let kept = k.kick(both()).await;
    assert!(matches!(kept, KickoffResult::Exists(_)), "{kept:?}");
    assert_eq!(ran(&kept).sections.current, vec![Summary, ChangeMap]);
    kickoffs.settled().await;
    assert_eq!(k.runs().await.len(), 2);
    assert!(k.attention().await.is_empty());

    let again = KickoffOptions {
        rerun: true,
        ..both()
    };
    assert_eq!(
        ran(&k.kick(again).await).sections.started,
        vec![Summary, ChangeMap]
    );
    k.finish().await;
}

#[tokio::test]
async fn prices_the_go_ahead_for_the_sections_about_to_run_leaving_out_current_ones() {
    let k = KickoffEnv::new().await;
    k.kick(KickoffOptions::default()).await;
    k.wait_for_go_ahead().await;
    let cost = |sections: Vec<ReportSection>, model: Option<VerificationModel>| {
        let k = &k;
        async move {
            let asked = k
                .kick(KickoffOptions {
                    sections: Some(sections),
                    choice: RunChoice {
                        model,
                        effort: None,
                    },
                    ..KickoffOptions::default()
                })
                .await;
            let KickoffResult::NeedsConfirmation {
                size: Some(size), ..
            } = asked
            else {
                panic!("expected a go-ahead, got {asked:?}");
            };
            size.estimated_cost_usd
        }
    };
    use ReportSection::{Risk, Tests};
    let one = cost(vec![Tests], None).await;
    assert!(one > 0.0);
    assert!(cost(vec![Tests, Risk], None).await > one);
    // The settings run everything on Haiku; a run on another model is priced at that model.
    let on_sonnet = cost(vec![Tests], Some(VerificationModel::Sonnet)).await;
    assert!(on_sonnet > one);
    assert!(cost(vec![Tests], Some(VerificationModel::Opus)).await > on_sonnet);

    // Once the test-quality check has a result for this head, it isn't priced again.
    k.kick(confirmed(Some(vec![Tests]))).await;
    k.release();
    let env = &k.env;
    env.until("the tests run", || async {
        let runs = k.runs().await;
        runs.len() == 1 && runs[0].1 == "succeeded"
    })
    .await;
    assert_eq!(
        cost(vec![Tests, Risk], None).await,
        cost(vec![Risk], None).await
    );
    assert_eq!(cost(vec![Risk], None).await, one);
    k.finish().await;
}

#[tokio::test]
async fn says_so_when_the_checkout_doesnt_finish_in_time() {
    let k = KickoffEnv::new().await;
    let gate = super::Gate::new();
    *k.env.knobs.checkout_gate.lock().unwrap() = Some(gate.clone());
    let state = &k.env.api.state;
    let deps = KickoffDeps {
        wait: Duration::from_millis(1),
        ..KickoffDeps::for_state(state)
    };
    let first = kick_off_verification_with(state, &github(1), KickoffOptions::default(), &deps)
        .await
        .unwrap();
    assert!(
        matches!(first, KickoffResult::WaitingForCheckout { .. }),
        "{first:?}"
    );
    let env = &k.env;
    env.until("the timeout notice", || async {
        k.attention().await.iter().any(|(kind, ..)| kind == "error")
    })
    .await;
    let notices = k.attention().await;
    assert_eq!(notices[0].1, "Verification report not started");
    assert!(
        notices[0]
            .2
            .as_deref()
            .unwrap()
            .contains("The checkout didn't finish")
    );

    // Let the clone finish, so it doesn't outlive the test.
    gate.open();
    env.until("the checkout to settle", || async {
        let (status,): (String,) =
            sqlx::query_as("SELECT worktree_status FROM review_workspace_prs")
                .fetch_one(k.env.api.db())
                .await
                .unwrap();
        status == "ready" || status == "error"
    })
    .await;
    k.finish().await;
}

#[tokio::test]
async fn shares_one_workspace_between_two_asks_made_at_once() {
    let k = KickoffEnv::new().await;
    let (a, b) = tokio::join!(
        k.kick(KickoffOptions::default()),
        k.kick(KickoffOptions::default())
    );
    assert!(
        matches!(
            a,
            KickoffResult::WaitingForCheckout {
                created_workspace: true,
                ..
            }
        ),
        "{a:?}"
    );
    assert!(
        matches!(
            b,
            KickoffResult::WaitingForCheckout {
                created_workspace: false,
                ..
            }
        ),
        "{b:?}"
    );
    assert_eq!(k.count("SELECT count(*) FROM review_workspaces").await, 1);
    k.wait_for_go_ahead().await;
    // One waiter, so one notice.
    assert_eq!(k.attention().await.len(), 1);
    k.finish().await;
}

#[tokio::test]
async fn says_so_when_the_checkout_fails() {
    let k = KickoffEnv::new().await;
    k.env
        .knobs
        .checkout_fails
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let first = k.kick(KickoffOptions::default()).await;
    assert!(
        matches!(first, KickoffResult::WaitingForCheckout { .. }),
        "{first:?}"
    );
    let env = &k.env;
    env.until("the failure notice", || async {
        k.attention().await.iter().any(|(kind, ..)| kind == "error")
    })
    .await;
    assert_eq!(k.attention().await[0].1, "Verification report not started");

    let again = k.kick(KickoffOptions::default()).await;
    let KickoffResult::Error { error } = &again else {
        panic!("expected an error, got {again:?}");
    };
    // The model gets a fixed message; git's output stays in the bell and the log.
    assert!(!error.contains("exploded"));
    let (status,): (String,) = sqlx::query_as("SELECT worktree_status FROM review_workspace_prs")
        .fetch_one(k.env.api.db())
        .await
        .unwrap();
    assert_eq!(status, "error");
    k.finish().await;
}

// ---------------------------------------------------------------------------
// Verification queue
// ---------------------------------------------------------------------------

impl KickoffEnv {
    async fn queue_bell(&self) -> Option<(String, String, Option<String>, Option<Value>)> {
        self.attention()
            .await
            .into_iter()
            .find(|(_, title, _, _)| title.starts_with("Verification queue"))
    }

    async fn wait_for_queue_bell(&self) {
        let env = &self.env;
        env.until("the queue's bell", || async {
            self.queue_bell().await.is_some()
        })
        .await;
    }

    fn queue(&self, id: Uuid) -> VerificationQueue {
        get_verification_queue(&self.env.api.state, id).expect("the queue is kept")
    }

    /// PR 1 checked out, with its summary check started and held open by the fake.
    async fn held_run(&self) {
        self.kick(KickoffOptions::default()).await;
        self.wait_for_go_ahead().await;
        self.clear_attention().await;
        let started = self
            .kick(confirmed(Some(vec![ReportSection::Summary])))
            .await;
        assert!(matches!(started, KickoffResult::Started(_)), "{started:?}");
    }

    async fn wait_for_queue_runs(&self, id: Uuid) {
        let env = &self.env;
        env.until("the queue joining PR 1's run", || async {
            !self.queue(id).current_run_ids.is_empty()
        })
        .await;
    }
}

#[tokio::test]
async fn keeps_the_model_and_effort_the_assistant_named_for_every_pr_it_checks() {
    let k = KickoffEnv::new().await;
    let choice: RunChoice =
        serde_json::from_value(json!({ "model": "haiku", "effort": "low" })).unwrap();
    let (queue, existing) = start_verification_queue(
        &k.env.api.state,
        vec![github(1)],
        vec![
            ReportSection::Summary,
            ReportSection::ChangeMap,
            ReportSection::Risk,
        ],
        choice,
    )
    .unwrap();
    assert!(!existing);
    assert_eq!(
        serde_json::to_value(k.queue(queue.id)).unwrap()["override"],
        json!({ "model": "haiku", "effort": "low" })
    );
    k.wait_for_queue_bell().await;
    k.finish().await;
}

#[tokio::test]
async fn skips_a_pr_that_needs_the_users_go_ahead_and_rings_one_bell_naming_it() {
    let k = KickoffEnv::new().await;
    let (queue, _) = start_verification_queue(
        &k.env.api.state,
        vec![github(1)],
        vec![ReportSection::Summary],
        RunChoice::default(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&queue.items).unwrap(),
        json!([{
            "ref": { "provider": "github", "owner": "o", "repo": "r", "number": 1 },
            "name": "r#1",
            "state": "running",
            "note": null,
        }])
    );
    k.wait_for_queue_bell().await;
    let done = k.queue(queue.id);
    assert!(done.finished);
    assert_eq!(done.items[0].state, QueueItemState::NeedsConfirmation);
    assert_eq!(done.items[0].note.as_deref(), Some("It's a large PR."));
    // The PR's own go-ahead bell stays quiet: the queue reports for it.
    let items = k.attention().await;
    assert_eq!(items.len(), 1, "{items:?}");
    let (kind, title, body, _) = &items[0];
    assert_eq!(
        (kind.as_str(), title.as_str(), body.as_deref()),
        (
            "info",
            "Verification queue finished: 0 of 1 checked",
            Some("r#1: needs your go-ahead. It's a large PR.")
        )
    );
    assert_eq!(k.count("SELECT count(*) FROM agent_runs").await, 0);
    k.finish().await;
}

#[tokio::test]
async fn starts_the_next_pr_only_once_the_last_ones_checks_end_and_runs_one_queue_at_a_time() {
    let k = KickoffEnv::new().await;
    k.held_run().await;
    let state = &k.env.api.state;
    let (queue, _) = start_verification_queue(
        state,
        vec![github(1), github(2), github(1)],
        vec![ReportSection::Summary],
        RunChoice::default(),
    )
    .unwrap();
    // A PR named twice is checked once.
    let names: Vec<&str> = queue.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["r#1", "r#2"]);
    k.wait_for_queue_runs(queue.id).await;
    assert_eq!(k.queue(queue.id).items[1].state, QueueItemState::Waiting);
    assert_eq!(
        k.count("SELECT count(*) FROM review_workspace_prs").await,
        1
    );
    let (same, existing) = start_verification_queue(
        state,
        vec![github(2)],
        vec![ReportSection::Summary],
        RunChoice::default(),
    )
    .unwrap();
    assert!(existing);
    assert_eq!(same.id, queue.id);

    k.release();
    k.wait_for_queue_bell().await;
    // PR 2 has no branch on the test remote, so its checkout fails.
    let states: Vec<(String, QueueItemState)> = k
        .queue(queue.id)
        .items
        .into_iter()
        .map(|i| (i.name, i.state))
        .collect();
    assert_eq!(
        states,
        [
            ("r#1".to_string(), QueueItemState::Done),
            ("r#2".to_string(), QueueItemState::Failed)
        ]
    );
    let (kind, title, ..) = k.queue_bell().await.unwrap();
    assert_eq!(
        (kind.as_str(), title.as_str()),
        ("error", "Verification queue finished: 1 of 2 checked")
    );
    k.finish().await;
}

#[tokio::test]
async fn cancels_the_pr_running_now_and_drops_the_rest() {
    let k = KickoffEnv::new().await;
    k.held_run().await;
    let state = &k.env.api.state;
    let (queue, _) = start_verification_queue(
        state,
        vec![github(1), github(2)],
        vec![ReportSection::Summary],
        RunChoice::default(),
    )
    .unwrap();
    k.wait_for_queue_runs(queue.id).await;
    assert!(cancel_verification_queue(state, queue.id));
    assert!(!cancel_verification_queue(state, queue.id));
    k.wait_for_queue_bell().await;
    let states: Vec<QueueItemState> = k
        .queue(queue.id)
        .items
        .into_iter()
        .map(|i| i.state)
        .collect();
    assert_eq!(
        states,
        [QueueItemState::Cancelled, QueueItemState::Cancelled]
    );
    let (kind, title, ..) = k.queue_bell().await.unwrap();
    assert_eq!(
        (kind.as_str(), title.as_str()),
        ("info", "Verification queue cancelled: 0 of 2 checked")
    );
    k.finish().await;
}
