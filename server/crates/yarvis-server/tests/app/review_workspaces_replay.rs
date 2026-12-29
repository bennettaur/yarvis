//! Tests for the replay set: which past PRs can go in it, what a replay is
//! told, where it must not show, and what it is compared with.

use serde_json::{Value, json};
use yarvis_server::AppState;
use yarvis_server::features::review_workspaces::fake_agents::write_agent_answers;
use yarvis_server::features::review_workspaces::kickoff::KickoffDeps;
use yarvis_server::features::review_workspaces::replay::{
    ReplayPlan, ReplayPr, add_replay_pr, compare_replays, plan_replay, remove_replay_pr,
    replay_candidates, replay_set, run_replay,
};
use yarvis_server::features::review_workspaces::service::ReviewResult;
use yarvis_server::features::review_workspaces::verification::{
    RepoVerificationSettings, ReportSection, repo_verification_settings_of,
};

use super::common::{cli_config, new_schema, server_command};
use super::review_workspaces_verification::triage::{recorded, with_triage};
use super::review_workspaces_verification::{
    Verify, at, context_dirs, detail, report_with_second_opinion,
};

const PR: &str = "gh:o/r/1";

impl Verify {
    fn state(&self) -> &AppState {
        &self.env.api.state
    }

    async fn add(&self, head: &str) -> ReviewResult<ReplayPr> {
        let deps = KickoffDeps::for_state(self.state());
        let (review, verification) = (deps.review.as_ref(), deps.verification.as_ref());
        add_replay_pr(self.state(), review, verification, PR, head).await
    }

    async fn plan(&self, label: &str) -> ReplayPlan {
        let deps = KickoffDeps::for_state(self.state());
        let (review, verification) = (deps.review.as_ref(), deps.verification.as_ref());
        plan_replay(self.state(), review, verification, label)
            .await
            .unwrap()
    }

    async fn replay(&self, plan: &ReplayPlan, stop: impl Future<Output = ()>) -> ReviewResult<()> {
        let deps = KickoffDeps::for_state(self.state());
        let (review, verification) = (deps.review.as_ref(), deps.verification.as_ref());
        run_replay(self.state(), review, verification, plan, |_| {}, stop).await
    }

    /// Replays the set under `label` and returns what it told the user.
    async fn told_by_replay(&self, label: &str) -> String {
        self.release();
        let deps = KickoffDeps::for_state(self.state());
        let (review, verification) = (deps.review.as_ref(), deps.verification.as_ref());
        let plan = self.plan(label).await;
        let lines = std::cell::RefCell::new(Vec::new());
        let report = |line: String| lines.borrow_mut().push(line);
        let never = std::future::pending();
        run_replay(self.state(), review, verification, &plan, report, never)
            .await
            .unwrap();
        lines.into_inner().join("\n")
    }

    /// Checks read every patch they are given from now on, so they answer in full.
    fn reads_everything(&self) {
        std::fs::write(self.fake_file("read-rest"), "").unwrap();
    }

    async fn remove(&self, head: &str) {
        let deps = KickoffDeps::for_state(self.state());
        remove_replay_pr(self.state(), deps.review.as_ref(), PR, head)
            .await
            .unwrap();
    }

    /// Feedback on a finding in src/a.ts, as the report's page would store it.
    async fn feedback(&self, head: &str, section: &str, verdict: Option<&str>, title: &str) {
        let run = self.runs().await[0].0;
        let acted = json!([{ "action": "posted-pr", "at": "2026-03-01T09:00:00Z" }]);
        sqlx::query(
            "INSERT INTO verification_feedback \
               (ref_key, run_id, head_sha, section, kind, item_key, item, verdict, actions, updated_at) \
             VALUES ($1, $2, $3, $4, 'finding', gen_random_uuid()::text, $5, $6, $7, clock_timestamp())",
        )
        .bind(PR)
        .bind(run)
        .bind(head)
        .bind(section)
        .bind(json!({ "title": title, "path": "src/a.ts", "line": 2 }))
        .bind(verdict)
        .bind(if verdict.is_none() { acted } else { json!([]) })
        .execute(self.env.api.db())
        .await
        .unwrap();
    }

    async fn draft(&self, head: &str, source_key: &str, title: &str, outcome: Option<&str>) {
        sqlx::query(
            "INSERT INTO review_drafts \
               (ref_key, source, source_key, label, path, line, head_sha, title, body, outcome) \
             VALUES ($1, 'verification', $2, '', 'src/a.ts', 2, $3, $4, '', $5)",
        )
        .bind(PR)
        .bind(source_key)
        .bind(head)
        .bind(title)
        .bind(outcome)
        .execute(self.env.api.db())
        .await
        .unwrap();
    }

    async fn replay_to_end(&self, label: &str) {
        self.release();
        let plan = self.plan(label).await;
        self.replay(&plan, std::future::pending()).await.unwrap();
    }

    async fn compare(&self, a: &str, b: &str) -> Value {
        let compared = compare_replays(self.env.api.db(), &[a.into(), b.into()]).await;
        serde_json::to_value(compared.unwrap()).unwrap()
    }

    /// The PR's checks run, then its author pushes and the checkout follows.
    /// Returns the head the checks ran at.
    async fn verified_then_pushed(&self, sections: &[&str]) -> (String, String, String) {
        let (ws, pr, _) = self.ready().await;
        self.first_pass(&ws, &pr, sections).await;
        let head = self.head_sha(&pr).await;
        let pushed = self
            .env
            .remote
            .push_to_pr("src/a.ts", "export const late = 9;\n");
        self.env
            .call("POST", &format!("/{ws}/prs/{pr}/refresh"), None)
            .await;
        self.env
            .until("the refresh", || async {
                self.head_sha(&pr).await == pushed
            })
            .await;
        (ws, pr, head)
    }

    /// Replay checkouts still on disk.
    fn checkouts(&self) -> usize {
        std::fs::read_dir(self.env.root().join(".review"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("7265706c"))
            .flat_map(|e| std::fs::read_dir(e.path()).unwrap())
            .count()
    }
}

fn runs_only(sections: &[ReportSection]) -> RepoVerificationSettings {
    RepoVerificationSettings {
        default_sections: sections.to_vec(),
        repo_verify: true,
        ..repo_verification_settings_of(None)
    }
}

fn refusal<T>(result: ReviewResult<T>) -> String {
    match result {
        Ok(_) => panic!("wasn't refused"),
        Err(e) => e.to_string(),
    }
}

#[tokio::test]
async fn a_replay_reads_the_recorded_commit_without_anything_later_and_shows_nowhere_else() {
    // Risk is one of the checks given CI results and review comments.
    let v = Verify::with_second_opinion(None).await;
    let mut report = report_with_second_opinion();
    report["risk"]["concerns"] = json!([at("b is never read", 2)]);
    write_agent_answers(v.fake_file("").as_path(), &report).unwrap();
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Risk, ReportSection::RepoVerify]);
    v.reads_everything();
    let (ws, pr, head) = v.verified_then_pushed(&["risk"]).await;
    let thread = |body: &str, at: &str| {
        json!({
            "id": body, "path": "src/a.ts", "line": 1, "side": "RIGHT", "isResolved": true,
            "isOutdated": false, "canReply": true, "canResolve": true, "canUnresolve": true,
            "comments": [{ "id": body, "author": "sam", "body": body, "createdAt": at }],
        })
    };
    let mut now: Value = serde_json::to_value(detail()).unwrap();
    now["reviewThreads"] = json!([
        thread("EARLY-REMARK", "2020-01-01T00:00:00Z"),
        thread("LATE-REMARK", "2999-01-01T00:00:00Z"),
    ]);
    now["checks"] = json!([{
        "name": "LATE-CHECK", "status": "COMPLETED", "conclusion": "FAILURE", "url": null,
    }]);
    *v.deps.detail.lock().unwrap() = serde_json::from_value(now).unwrap();
    let before = v.checklist(&ws, &pr).await;
    let runs_before = v.runs().await.len();

    let added = v.add(&head[..8]).await.unwrap();
    assert_eq!(added.head_sha, head);
    assert!(added.base_recorded);
    let plan = v.plan("before").await;
    assert_eq!(plan.prs.len(), 1);
    assert_eq!(
        plan.prs[0].sections,
        [ReportSection::Risk, ReportSection::SecondOpinion]
    );
    assert!(plan.prs[0].estimated_cost_usd > 0.0);
    assert_eq!(v.runs().await.len(), runs_before, "planning starts nothing");

    v.hold();
    let look = async {
        let (ctx, stdin, _) = v.held_context().await;
        let told = std::fs::read_to_string(ctx.join("pr.md")).unwrap() + &stdin;
        assert!(told.contains("EARLY-REMARK"), "{told}");
        assert!(!told.contains("LATE-"), "{told}");
        assert!(told.contains("[resolution unknown]"), "{told}");
        assert!(!told.contains("[open]"), "{told}");
        let patch = std::fs::read_to_string(ctx.join("patches/src/a.ts.diff")).unwrap();
        assert!(patch.contains("export const b = 3;"), "{patch}");
        assert!(!patch.contains("late"), "{patch}");
        assert_eq!(v.checkouts(), 1);
        v.release();
    };
    let (ran, ()) = tokio::join!(v.replay(&plan, std::future::pending()), look);
    ran.unwrap();

    let runs = v.runs().await;
    let replayed: Vec<&Value> = runs
        .iter()
        .map(|r| &r.3)
        .filter(|meta| meta["replayLabel"] == "before")
        .collect();
    assert_eq!(replayed.len(), 2);
    for meta in replayed {
        for key in ["workspaceId", "prId", "refKey"] {
            assert!(meta.get(key).is_none(), "{key} would show it on the PR");
        }
    }
    assert_eq!(v.checklist(&ws, &pr).await, before);
    assert_eq!(replay_candidates(v.env.api.db()).await.unwrap().len(), 1);
    assert_eq!(v.sandbox.ran(), Vec::<Vec<String>>::new());
    let (proofs,): (i64,) = sqlx::query_as("SELECT count(*) FROM claim_proofs")
        .fetch_one(v.env.api.db())
        .await
        .unwrap();
    assert_eq!(proofs, 0, "a replay never runs a claim's test");
    assert_eq!(v.checkouts(), 0);

    // The second opinion judged this replay's finding, not the first report's.
    let compared = v.compare("before", "after").await;
    let side = &compared["prs"][0]["sides"][0];
    assert_eq!(
        side["report"]["risk"]["concerns"][0]["secondOpinion"]["verdict"], "disagree",
        "{side}"
    );
    assert_eq!(side["report"]["risk"]["concerns"][0]["folded"], true);
    assert!(compared["prs"][0]["sides"][1].is_null());

    // Done under this label, and still to do under another.
    assert!(v.plan("before").await.prs.is_empty());
    assert_eq!(v.plan("after").await.prs.len(), 1);
}

#[tokio::test]
async fn a_replay_starts_the_agent_of_a_check_the_rules_had_skipped() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[
        ReportSection::Rollout,
        ReportSection::ExternalServices,
        ReportSection::Bugs,
    ]);
    v.reads_everything();
    let gated = ["rollout", "externalServices"];
    let (_, _, head) = v
        .verified_then_pushed(&["rollout", "externalServices", "bugs"])
        .await;
    let told = || v.told_of_external_services("bug-hunter");
    assert_eq!(told().as_deref(), Some("no"));
    v.add(&head).await.unwrap();
    v.replay_to_end("before").await;
    assert_eq!(told().as_deref(), Some("yes"));
    let runs = v.runs().await;
    for section in gated {
        let skipped: Vec<bool> = runs
            .iter()
            .filter(|(_, _, _, meta)| meta["sections"] == json!([section]))
            .map(|(_, _, _, meta)| meta.get("notNeeded").is_some())
            .collect();
        assert_eq!(skipped, [true, false], "{section}");
    }
}

#[tokio::test]
async fn a_replay_asks_the_decision_model_nothing() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Malice]);
    v.reads_everything();
    let (ws, pr, head) = v.verified_then_pushed(&["malice"]).await;
    v.add(&head).await.unwrap();
    let model = with_triage(&v, "trial").await;
    v.replay_to_end("before").await;
    // The PR's own check does ask, about its one binary file.
    v.first_pass(&ws, &pr, &["malice"]).await;
    recorded(&v.env.api, 1).await;
    assert_eq!(model.calls().len(), 1);
}

#[tokio::test]
async fn a_stopped_replay_cancels_its_checks_and_carries_on_later() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Tests]);
    v.reads_everything();
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    v.add(&head).await.unwrap();
    v.hold();
    let plan = v.plan("before").await;
    let started = async {
        v.held_context().await;
    };
    let stopped = refusal(v.replay(&plan, started).await);
    assert!(stopped.starts_with("stopped"), "{stopped}");
    let statuses: Vec<String> = v.runs().await.into_iter().map(|r| r.1).collect();
    assert_eq!(statuses, ["succeeded", "cancelled"]);
    assert_eq!(v.checkouts(), 0);

    v.replay_to_end("before").await;
    assert!(v.plan("before").await.prs.is_empty());
}

#[tokio::test]
async fn a_replayed_claim_ledger_reads_what_was_kept_and_its_blind_copy_goes_when_it_stops() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Claims]);
    v.reads_everything();
    let (_, _, head) = v.verified_then_pushed(&["claims"]).await;
    v.add(&head).await.unwrap();
    v.deps.detail.lock().unwrap().body = "LATE-BODY".into();
    v.hold();
    let given = ["given-claims-lister.txt", "given-behaviour-reader.txt"];
    for name in given {
        std::fs::remove_file(v.fake_file(name)).unwrap();
    }
    let plan = v.plan("before").await;
    let look = async {
        for name in given {
            v.wait_for_fake(name).await;
        }
        let [lister, reader] = given.map(|name| v.read_fake(name));
        let read = |path: String| std::fs::read_to_string(path).unwrap();
        let folder = |given: &str| given.lines().next().unwrap().to_string();
        let story = read(folder(&lister) + "/pr.md");
        assert!(story.contains("Changes a and renames old."), "{story}");
        assert!(!story.contains("LATE-BODY"), "{story}");

        let copy = folder(&reader);
        assert!(copy.ends_with("/checkout"), "{copy}");
        assert!(read(format!("{copy}/src/a.ts")).contains("export const b = 3;"));
        let told = reader + &read(format!("{copy}/../context/index.md"));
        assert!(!told.contains("renames old"), "{told}");
        assert!(!std::path::Path::new(&format!("{copy}/../context/pr.md")).exists());
        assert_eq!(v.checkouts(), 1);
    };
    let stopped = refusal(v.replay(&plan, look).await);
    assert!(stopped.starts_with("stopped"), "{stopped}");
    assert!(context_dirs(&v).is_empty());
    assert_eq!(v.checkouts(), 0);

    // What no claim covers is neither a problem nor an answer about one.
    v.feedback(&head, "claims", Some("accepted"), "a is now 2")
        .await;
    sqlx::query("UPDATE verification_feedback SET kind = 'unclaimed'")
        .execute(v.env.api.db())
        .await
        .unwrap();
    assert_eq!(
        replay_candidates(v.env.api.db()).await.unwrap()[0].answers,
        0
    );
    v.replay_to_end("before").await;
    let compared = v.compare("before", "after").await;
    let pr = &compared["prs"][0];
    let side = &pr["sides"][0];
    assert_eq!(
        side["report"]["claims"]["unclaimed"][0]["behaviour"],
        "a is now 2"
    );
    assert_eq!((&pr["known"], &pr["leftOut"]), (&json!([]), &json!(0)));
    // The second opinion's own finding.
    assert_eq!(side["unjudged"], 1);
}

#[tokio::test]
async fn only_one_replay_runs_at_a_time() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Tests]);
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    v.add(&head).await.unwrap();
    v.hold();
    let plan = v.plan("before").await;
    let second = async {
        v.held_context().await;
        // Stopped at once, so one that did start fails the test rather than hanging it.
        let refused = refusal(v.replay(&plan, std::future::ready(())).await);
        assert_eq!(refused, "another replay is running on this database");
        v.release();
    };
    let (first, ()) = tokio::join!(v.replay(&plan, std::future::pending()), second);
    first.unwrap();
}

#[tokio::test]
async fn a_pr_goes_in_once_and_only_with_the_diff_its_checks_read() {
    let v = Verify::with_second_opinion(None).await;
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    let db = v.env.api.db();
    assert!(refusal(v.add("abc").await).contains("at least 7"));
    assert!(refusal(v.add("0000000").await).contains("no checks ran"));

    // Checks from before the base was recorded: git says what it was.
    sqlx::query("UPDATE agent_runs SET meta = meta - 'mergeBaseSha'")
        .execute(db)
        .await
        .unwrap();
    let added = v.add(&head).await.unwrap();
    assert!(!added.base_recorded);
    assert!(refusal(v.add(&head).await).contains("already in the set"));
    v.remove(&head[..7]).await;
    assert!(replay_set(db).await.unwrap().is_empty());
    let deps = KickoffDeps::for_state(v.state());
    let nothing = plan_replay(
        v.state(),
        deps.review.as_ref(),
        deps.verification.as_ref(),
        "before",
    );
    assert!(refusal(nothing.await).starts_with("The set is empty"));

    // A base that would give another diff than the checks counted.
    sqlx::query(
        "UPDATE agent_runs SET meta = meta || jsonb_build_object('mergeBaseSha', $1::text)",
    )
    .bind(&head)
    .execute(db)
    .await
    .unwrap();
    assert!(refusal(v.add(&head).await).contains("its base has changed"));
}

#[tokio::test]
async fn what_the_user_said_about_a_pr_is_what_replays_are_compared_with() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Tests]);
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    let db = v.env.api.db();
    let candidates = replay_candidates(db).await.unwrap();
    assert_eq!((candidates[0].answers, candidates[0].in_set), (0, false));

    let unused = "b is never read and untested";
    // Said again on a later run: the newer answer is the one that counts.
    v.feedback(&head, "tests", Some("accepted"), unused).await;
    v.feedback(&head, "tests", Some("rejected"), unused).await;
    v.feedback(&head, "tests", None, "Retry drops the last item")
        .await;
    // From a check that no replay runs.
    v.feedback(
        &head,
        "repoVerify",
        Some("accepted"),
        "Breaks the export rule",
    )
    .await;
    // Says the opposite of the feedback on the same problem, which wins.
    v.draft(&head, "tests:src/a.ts:a", unused, Some("accepted"))
        .await;
    v.draft(
        &head,
        "tests:src/a.ts:b",
        "Token reaches the log",
        Some("edited"),
    )
    .await;
    v.draft(&head, "tests:src/a.ts:c", "Nobody answered this", None)
        .await;
    // Must-read flags and claims aren't among a replay's problems.
    v.draft(
        &head,
        "flag:src/a.ts:d",
        "Check the lock order",
        Some("accepted"),
    )
    .await;
    v.draft(&head, "claim:src/a.ts:e", "Adds a cache", Some("dropped"))
        .await;
    assert_eq!(replay_candidates(db).await.unwrap()[0].answers, 8);

    v.add(&head).await.unwrap();
    v.replay_to_end("before").await;
    let compared = v.compare("before", "after").await;
    let pr = &compared["prs"][0];
    let side = &pr["sides"][0];
    let mut found: Vec<(&str, bool, bool)> = pr["known"]
        .as_array()
        .unwrap()
        .iter()
        .zip(side["reported"].as_array().unwrap())
        .map(|(k, reported)| {
            let agreed = k["agreed"].as_bool().unwrap();
            (
                k["title"].as_str().unwrap(),
                agreed,
                reported.as_bool().unwrap(),
            )
        })
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("Retry drops the last item", true, false),
            ("Token reaches the log", true, false),
            (unused, false, true),
        ]
    );
    assert_eq!(pr["leftOut"], 3);
    // The second opinion's own finding, which nobody has judged.
    assert_eq!(side["unjudged"], 1);
}

#[tokio::test]
async fn a_check_that_answered_in_part_is_named_and_runs_again() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Tests]);
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    v.add(&head).await.unwrap();
    let told = v.told_by_replay("before").await;
    assert!(
        told.contains("tests is incomplete: 4 changed files not read"),
        "{told}"
    );
    // The second opinion again too, since it judged the answer that is replaced.
    assert_eq!(
        v.plan("before").await.prs[0].sections,
        [ReportSection::Tests, ReportSection::SecondOpinion]
    );

    v.reads_everything();
    let told = v.told_by_replay("before").await;
    assert!(told.ends_with(": done"), "{told}");
    assert!(v.plan("before").await.prs.is_empty());
}

#[tokio::test]
async fn time_leaves_out_a_run_whose_end_was_never_seen() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Tests]);
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    v.add(&head).await.unwrap();
    v.replay_to_end("before").await;
    // As a killed replay leaves one, for the next replay's sweep to find.
    sqlx::query(
        "UPDATE agent_runs SET status = 'running', finished_at = NULL, \
             started_at = now() - interval '1 day' \
         WHERE meta->>'replayLabel' = 'before' AND meta->'sections' ? 'tests'",
    )
    .execute(v.env.api.db())
    .await
    .unwrap();
    v.replay_to_end("before").await;
    let compared = v.compare("before", "after").await;
    let seconds = compared["prs"][0]["sides"][0]["runSeconds"].as_i64();
    assert!(seconds.unwrap() < 3600, "{seconds:?}");
    let swept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_runs WHERE error LIKE 'interrupted%' \
           AND finished_at - started_at > interval '23 hours'",
    )
    .fetch_one(v.env.api.db())
    .await
    .unwrap();
    assert_eq!(swept, 1);
}

#[tokio::test]
async fn a_pr_added_again_starts_without_its_old_results() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Tests]);
    v.reads_everything();
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    v.add(&head).await.unwrap();
    v.replay_to_end("before").await;
    assert!(v.plan("before").await.prs.is_empty());

    v.remove(&head).await;
    v.add(&head).await.unwrap();
    assert_eq!(v.plan("before").await.prs[0].sections.len(), 2);
    let compared = v.compare("before", "after").await;
    assert_eq!(compared["prs"][0]["sides"], json!([null, null]));
}

#[tokio::test]
async fn a_replay_records_the_settings_it_ran_with() {
    let v = Verify::with_second_opinion(None).await;
    let with_playbook = |text: &str| RepoVerificationSettings {
        verify_playbook: Some(text.into()),
        ..runs_only(&[ReportSection::Tests, ReportSection::PlaybookVerify])
    };
    *v.deps.repo.lock().unwrap() = with_playbook("Check the export rule.");
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    v.add(&head).await.unwrap();
    v.replay_to_end("before").await;
    *v.deps.repo.lock().unwrap() = with_playbook("Check the import rule.");
    v.replay_to_end("after").await;

    let compared = v.compare("before", "after").await;
    let sides = &compared["prs"][0]["sides"];
    let (before, after) = (&sides[0], &sides[1]);
    let setup = &before["setups"][0];
    assert_eq!(before["setups"].as_array().unwrap().len(), 1);
    assert_eq!(
        setup["sections"],
        json!(["tests", "playbookVerify", "secondOpinion"])
    );
    assert_eq!(setup["secondOpinion"], true);
    assert!(setup["playbook"].is_string());
    assert_ne!(setup["playbook"], after["setups"][0]["playbook"]);
    let model = before["models"]["tests"].as_str().unwrap();
    assert!(model.contains("haiku"), "{model}");
    assert_eq!(before["models"], after["models"]);
}

#[tokio::test]
async fn removing_a_pr_clears_a_killed_replays_checkout_but_not_a_running_ones() {
    let v = Verify::with_second_opinion(None).await;
    *v.deps.repo.lock().unwrap() = runs_only(&[ReportSection::Tests]);
    let (_, _, head) = v.verified_then_pushed(&["tests"]).await;
    v.add(&head).await.unwrap();
    v.hold();
    let plan = v.plan("before").await;
    {
        let running = v.replay(&plan, std::future::pending());
        let look = async {
            v.held_context().await;
            v.remove(&head).await;
            assert_eq!(v.checkouts(), 1, "a replay is still reading it");
        };
        // Dropped partway, as a killed one ends.
        tokio::select! {
            _ = running => panic!("the replay ended"),
            () = look => {}
        }
    }
    v.add(&head).await.unwrap();
    assert_eq!(v.checkouts(), 1);
    // The killed one's lock goes once Postgres sees its connection closed.
    v.env
        .until("the lock to go", || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_locks l JOIN pg_database d \
                 ON d.oid = l.database WHERE l.locktype = 'advisory' AND d.datname = current_database()")
                .fetch_one(v.env.api.db())
                .await
                .unwrap()
                == 0
        })
        .await;
    v.remove(&head).await;
    assert_eq!(v.checkouts(), 0);
    v.release();
}

#[tokio::test]
async fn the_commands_logs_are_redacted() {
    let dir = tempfile::tempdir().unwrap();
    // The path of a leftover file in it is logged.
    let data_dir = dir.path().join("sk-ant-abcdef0123456789abcdef");
    std::fs::create_dir(&data_dir).unwrap();
    std::fs::write(data_dir.join("server.db"), "").unwrap();
    let config = dir.path().join("server.toml");
    std::fs::write(&config, cli_config(&data_dir, &new_schema().await)).unwrap();
    let output = server_command()
        .args(["--config", config.to_str().unwrap(), "replay", "list"])
        .output()
        .unwrap();
    let logged = String::from_utf8(output.stderr).unwrap();
    assert!(logged.contains("server.db isn't used"), "{logged}");
    assert!(!logged.contains("sk-ant-abcdef"), "{logged}");
}
