//! A repo's decision checks on a PR: what the decision model is sent, what its
//! answers become, and that none of it reaches the verification report.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::agents::decision_model::App;
use crate::common::features::Api;
use crate::common::until;
use crate::review_workspaces_core::fixture::{TestRemote, sh, write};
use crate::review_workspaces_core::{Env, github_json};

struct Checks {
    env: Env,
    /// Serves the decision model `env`'s settings name.
    model: App,
    repo: String,
    ws: String,
    pr: String,
}

/// A change every decision model can judge.
const A_TS: (&str, &str) = ("src/a.ts", "export const a = 2;\nexport const b = 3;\n");

fn check(name: &str, question: &str) -> Value {
    json!({ "name": name, "question": question })
}

fn built_in(id: &str) -> Value {
    json!({ "name": "", "question": "", "builtin": id })
}

fn no_debug_code() -> Value {
    json!([check("Debug code", "Does it add debug code?")])
}

/// An env whose PR #1 changes only `files`. The fixture's own PR has files no
/// model can judge.
async fn pr_changing(files: &[(&str, &str)]) -> Env {
    let env = Env::new().await;
    sh(&env.remote.work, &["branch", "-f", "feature", "main~1"]);
    for (path, content) in files {
        env.remote.push_to_pr(path, content);
    }
    env
}

impl Checks {
    /// PR #1, changing only [`A_TS`], on a registered repo with `checks`.
    async fn new(api_kind: &str, checks: Value) -> Self {
        Self::on(pr_changing(&[A_TS]).await, api_kind, checks).await
    }

    async fn on(mut env: Env, api_kind: &str, checks: Value) -> Self {
        let model = App::on(api_kind, Api::without_db().await).await;
        model.decision_model_with(json!({})).await;
        env.api.state.settings = model.state().settings.clone();
        let (status, repo) = env
            .api
            .call(
                "POST",
                "/api/repos",
                Some(json!({ "cloneUrl": "git@github.com:o/r.git", "decisionChecks": checks })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{repo}");
        let (ws, pr, _) = env.ready_workspace(github_json(1)).await;
        Self {
            env,
            model,
            repo: repo["id"].as_str().unwrap().into(),
            ws,
            pr,
        }
    }

    fn says(&self, answer: &str) {
        self.model
            .answering(Some(json!({ "reason": "because", "answer": answer })));
    }

    async fn call(&self, method: &str, route: &str) -> (StatusCode, Value) {
        self.env
            .call(
                method,
                &format!("/{}/prs/{}/{route}", self.ws, self.pr),
                None,
            )
            .await
    }

    async fn read(&self) -> Value {
        let (status, body) = self.call("GET", "decision-checks").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn start(&self) -> Value {
        let (status, body) = self.call("POST", "decision-checks").await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        body
    }

    async fn ended(&self) -> Value {
        until("the run to end", async || {
            let body = self.read().await;
            (body["run"]["status"] != "running").then_some(body)
        })
        .await
    }

    /// Runs the checks and returns the first one's result.
    async fn result(&self) -> Value {
        self.start().await;
        let body = self.ended().await;
        assert_eq!(body["run"]["status"], "succeeded", "{body}");
        body["checks"][0]["result"].clone()
    }
}

#[tokio::test]
async fn a_check_is_asked_about_every_changed_file_and_names_those_that_fail() {
    let env = pr_changing(&[("docs/notes.md", "notes\n"), A_TS]).await;
    let checks = Checks::on(env, "ollama", no_debug_code()).await;
    checks.says("yes");
    let result = checks.result().await;
    assert_eq!(result["status"], "failed");
    let failed = |path: &str| json!({ "path": path, "status": "failed", "probability": null, "note": "because" });
    assert_eq!(
        result["files"],
        json!([failed("docs/notes.md"), failed("src/a.ts")])
    );

    let calls = checks.model.calls();
    assert_eq!(calls.len(), 2);
    let system = calls[1]["messages"][0]["content"].as_str().unwrap();
    let prompt = calls[1]["messages"][1]["content"].as_str().unwrap();
    assert!(system.contains("Does it add debug code?"), "{system}");
    assert!(system.contains("the question doesn't apply"), "{system}");
    assert!(prompt.starts_with("<patch-") && prompt.contains("+export const b = 3;"));
    // The PR's author writes the title, which could argue for a pass.
    assert!(!calls[1].to_string().contains("Feature work"));

    let read = checks.read().await;
    let row = checks.env.pr_row(&checks.pr).await;
    assert!(row["mergeBaseSha"].is_string(), "{row}");
    assert_eq!(read["resultHeadSha"], row["headSha"]);
    assert_eq!(read["resultMergeBaseSha"], row["mergeBaseSha"]);
    assert_eq!(read["resultModel"], "jev");
}

#[tokio::test]
async fn an_answer_keeps_the_base_it_was_judged_on_when_the_base_moves() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.says("no");
    assert_eq!(checks.result().await["status"], "passed");
    let judged_on = checks.env.pr_row(&checks.pr).await["mergeBaseSha"].clone();
    sqlx::query("UPDATE review_workspace_prs SET merge_base_sha = 'moved' WHERE id = $1::uuid")
        .bind(&checks.pr)
        .execute(checks.env.api.db())
        .await
        .unwrap();
    assert_eq!(checks.read().await["resultMergeBaseSha"], judged_on);
}

#[tokio::test]
async fn a_failed_check_leaves_the_verification_checklist_as_it_was() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    let row = checks.env.pr_row(&checks.pr).await;
    let head = row["headSha"].as_str().unwrap();
    sqlx::query(
        "INSERT INTO agent_runs (kind, target_key, status, instance, result, meta, started_at)
         VALUES ('verification-report', $1, 'succeeded', 'test', $2, $3, now())",
    )
    .bind(format!("gh:o/r/1@{head}"))
    .bind(json!({ "quality": { "status": "issues", "findings": [{
        "title": "b is never read", "detail": "d", "severity": "medium",
        "path": "src/a.ts", "line": 2, "quote": "export const b = 3;", "security": false,
    }] } }))
    .bind(json!({
        "refKey": "gh:o/r/1", "headSha": head, "sections": ["quality"], "format": 2,
    }))
    .execute(checks.env.api.db())
    .await
    .unwrap();
    let (_, before) = checks.call("GET", "verification").await;
    assert!(before.to_string().contains("b is never read"), "{before}");
    let (status, drafts) = checks.call("GET", "drafts").await;
    assert_eq!(status, StatusCode::OK, "{drafts}");
    checks.says("yes");
    assert_eq!(checks.result().await["status"], "failed");
    assert_eq!(checks.call("GET", "verification").await.1, before);
    assert_eq!(checks.call("GET", "drafts").await.1, drafts);
}

#[tokio::test]
async fn a_probability_decides_between_failed_unsure_and_passed() {
    let checks = Checks::new("systemone", no_debug_code()).await;
    for (yes, status) in [(0.95, "failed"), (0.5, "unsure"), (0.05, "passed")] {
        checks.model.probabilities(json!({ "breaksRule": yes }));
        let result = checks.result().await;
        assert_eq!(result["status"], status);
        if status == "passed" {
            assert_eq!(result["passedFiles"], 1);
            assert_eq!(result["files"], json!([]));
        } else {
            assert_eq!(result["files"][0]["probability"], yes);
        }
    }
}

#[tokio::test]
async fn an_answer_that_isnt_among_the_choices_is_not_judged() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks
        .model
        .answering(Some(json!({ "reason": "r", "answer": "maybe" })));
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged");
    assert!(result["files"][0]["note"].is_string(), "{result}");
}

#[tokio::test]
async fn a_server_error_is_asked_again() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.model.answering(None);
    checks.start().await;
    until("the first call", async || {
        (!checks.model.calls().is_empty()).then_some(())
    })
    .await;
    checks.says("no");
    let result = checks.ended().await["checks"][0]["result"].clone();
    assert_eq!(result["status"], "passed", "{result}");
}

/// Has the PR add a submodule at `path`.
pub(crate) fn add_submodule(remote: &TestRemote, path: &str) {
    let work = &remote.work;
    sh(work, &["checkout", "-q", "feature"]);
    let entry = format!("160000,{},{path}", "1".repeat(40));
    sh(work, &["update-index", "--add", "--cacheinfo", &entry]);
    sh(work, &["commit", "-q", "-m", "a submodule"]);
    remote.publish_pr();
}

#[tokio::test]
async fn a_moved_submodule_keeps_every_check_from_passing() {
    let env = pr_changing(&[A_TS]).await;
    add_submodule(&env.remote, "vendor/lib");
    let intent = built_in("malicious-intent");
    let checks = Checks::on(env, "ollama", json!([check("Logs", "Any?"), intent])).await;
    checks.says("no");
    checks.result().await;
    let read = checks.read().await;
    for i in 0..2 {
        let result = &read["checks"][i]["result"];
        assert_eq!(result["status"], "notJudged", "{read}");
        assert_eq!(result["passedFiles"], 1);
        assert_eq!(result["files"][0]["path"], "vendor/lib");
        let note = result["files"][0]["note"].as_str().unwrap();
        assert!(note.contains("submodule"), "{note}");
    }

    checks.says("yes");
    assert_eq!(checks.result().await["status"], "failed");
}

#[tokio::test]
async fn a_nul_in_the_models_reason_doesnt_lose_the_answer() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.model.answering(Some(
        json!({ "reason": "it adds \u{0}logging", "answer": "yes" }),
    ));
    let result = checks.result().await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["files"][0]["note"], "it adds logging");
}

#[tokio::test]
async fn a_nul_in_a_malformed_answer_doesnt_lose_the_run() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.model.answering(Some(
        json!({ "reason": "r", "answer": format!("may\u{0}be {}", "x".repeat(500)) }),
    ));
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged");
    let note = result["files"][0]["note"].as_str().unwrap();
    assert!(!note.contains("\u{0}") && note.len() < 300, "{note:?}");
}

#[tokio::test]
async fn a_secret_the_model_quotes_is_redacted() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    let token = format!("ghp_{}", "a1B2".repeat(9));
    checks.model.answering(Some(
        json!({ "reason": format!("it logs {token}"), "answer": "yes" }),
    ));
    let result = checks.result().await;
    let note = result["files"][0]["note"].as_str().unwrap();
    assert!(note.contains("it logs") && !note.contains(&token), "{note}");
}

#[tokio::test]
async fn a_result_that_cant_be_saved_ends_the_run_and_lets_another_start() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.says("no");
    sqlx::query(
        "ALTER TABLE agent_runs ADD CONSTRAINT refuses_results
         CHECK (kind <> 'decision-checks' OR result IS NULL)",
    )
    .execute(checks.env.api.db())
    .await
    .unwrap();
    checks.start().await;
    let body = checks.ended().await;
    assert_eq!(body["run"]["status"], "failed");
    assert_eq!(body["run"]["error"], "the results couldn't be saved");
    checks.start().await;
    checks.ended().await;
}

#[tokio::test]
async fn a_model_that_refuses_long_requests_gets_more_at_once() {
    let env = pr_changing(&[("long.txt", &"a line of text\n".repeat(1000))]).await;
    let checks = Checks::on(env, "systemone", no_debug_code()).await;
    checks.model.probabilities(json!({ "breaksRule": 0.05 }));
    assert_eq!(checks.result().await["status"], "passed");
    assert_eq!(checks.model.calls().len(), 1);
}

#[tokio::test]
async fn a_change_that_doesnt_fit_the_model_is_never_sent() {
    let env = pr_changing(&[
        // One hunk, longer than an Ollama decision model's window.
        ("long.txt", &"a line of text\n".repeat(1000)),
        // Over the 2 MiB cap on reading a patch at all.
        ("longer.txt", &"a line of text\n".repeat(150_000)),
    ])
    .await;
    let checks = Checks::on(env, "ollama", no_debug_code()).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged");
    let notes: Vec<&str> = result["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["note"].as_str().unwrap())
        .collect();
    assert_eq!(notes.len(), 2, "{result}");
    assert!(notes[0].contains("too big to send"), "{result}");
    assert!(notes[1].contains("too big to read"), "{result}");
    assert_eq!(checks.model.calls().len(), 0);
}

/// Has the PR add each of `blocks` to a file from its base, far enough apart
/// that the file's patch has a hunk for each.
fn add_blocks(remote: &TestRemote, blocks: &[&str]) {
    let work = &remote.work;
    let gap = "unchanged\n".repeat(50);
    write(work, "blocks.txt", gap.repeat(blocks.len() - 1));
    sh(work, &["add", "-A"]);
    sh(work, &["commit", "-q", "-m", "a long file"]);
    let bare = remote.bare.to_string_lossy().into_owned();
    sh(work, &["push", "-q", &bare, "main"]);
    sh(work, &["checkout", "-q", "feature"]);
    sh(work, &["merge", "-q", "--no-edit", "main"]);
    sh(work, &["checkout", "-q", "main"]);
    remote.push_to_pr("blocks.txt", &blocks.join(&gap));
}

#[tokio::test]
async fn a_change_judged_only_in_part_never_passes() {
    let env = pr_changing(&[]).await;
    let too_big = "a line of text\n".repeat(1000);
    add_blocks(&env.remote, &[&too_big, "the last line\n"]);
    let checks = Checks::on(env, "ollama", no_debug_code()).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged", "{result}");
    let calls = checks.model.calls();
    assert_eq!(calls.len(), 1);
    let system = calls[0]["messages"][0]["content"].as_str().unwrap();
    let prompt = calls[0]["messages"][1]["content"].as_str().unwrap();
    assert!(system.contains("part 1 of 2"), "{system}");
    assert!(prompt.contains("+the last line") && !prompt.contains("+a line of text"));
}

#[tokio::test]
async fn a_built_in_check_reads_a_big_change_in_parts() {
    let env = pr_changing(&[]).await;
    let blocks = ["first\n", "second\n", "third\n"].map(|line| line.repeat(2000 / line.len()));
    add_blocks(&env.remote, &blocks.each_ref().map(String::as_str));
    let checks = Checks::on(env, "ollama", json!([built_in("malicious-intent")])).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "passed", "{result}");
    assert_eq!(result["passedFiles"], 1);
    let calls = checks.model.calls();
    assert_eq!(calls.len(), 3);
    for (i, line) in ["+first", "+second", "+third"].into_iter().enumerate() {
        let system = calls[i]["messages"][0]["content"].as_str().unwrap();
        let prompt = calls[i]["messages"][1]["content"].as_str().unwrap();
        assert!(system.contains(&format!("part {} of 3", i + 1)), "{system}");
        assert!(prompt.contains(line), "{prompt}");
    }
}

#[tokio::test]
async fn a_built_in_question_leaves_less_room_for_a_new_file() {
    let env = pr_changing(&[("new.txt", &"a line of text\n".repeat(250))]).await;
    let both = json!([
        built_in("malicious-intent"),
        check("Debug code", "Does it add debug code?")
    ]);
    let checks = Checks::on(env, "ollama", both).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged", "{result}");
    let note = result["files"][0]["note"].as_str().unwrap();
    assert!(note.contains("too big to send"), "{note}");
    let read = checks.read().await;
    assert_eq!(read["checks"][1]["result"]["status"], "passed", "{read}");
    assert_eq!(checks.model.calls().len(), 1);
}

#[tokio::test]
async fn code_git_sees_as_renamed_to_a_lockfile_is_judged() {
    let env = pr_changing(&[A_TS]).await;
    let work = &env.remote.work;
    sh(work, &["checkout", "-q", "feature"]);
    sh(work, &["mv", "src/old.ts", "yarn.lock"]);
    sh(work, &["commit", "-q", "-m", "rename"]);
    env.remote.publish_pr();
    let checks = Checks::on(env, "ollama", no_debug_code()).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "passed", "{result}");
    assert_eq!(result["passedFiles"], 2);
    assert_eq!(result["skippedLockfiles"], 0);
    let renamed = checks.model.calls()[1].to_string();
    assert!(renamed.contains("rename from src/old.ts"), "{renamed}");
}

#[tokio::test]
async fn a_pr_with_only_skipped_files_doesnt_pass() {
    let env = pr_changing(&[("logo.png", "PNG\0"), ("yarn.lock", "a\n")]).await;
    let checks = Checks::on(env, "ollama", no_debug_code()).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged");
    assert_eq!(result["skippedBinary"], 1);
    assert_eq!(result["skippedLockfiles"], 1);
    assert_eq!(checks.model.calls().len(), 0);
}

#[tokio::test]
async fn a_source_file_git_reads_as_binary_keeps_the_check_from_passing() {
    let env = pr_changing(&[A_TS, ("src/hidden.ts", "console.log(token);\0\n")]).await;
    let checks = Checks::on(env, "ollama", no_debug_code()).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged");
    assert_eq!(
        (&result["passedFiles"], &result["skippedBinary"]),
        (&json!(1), &json!(0))
    );
    assert_eq!(result["files"][0]["path"], "src/hidden.ts");
    assert!(
        result["files"][0]["note"]
            .as_str()
            .unwrap()
            .contains("binary")
    );
}

#[tokio::test]
async fn an_answer_isnt_shown_for_a_reworded_check() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.says("no");
    assert_eq!(checks.result().await["status"], "passed");
    let (status, _) = checks
        .env
        .api
        .call(
            "PATCH",
            &format!("/api/repos/{}", checks.repo),
            Some(json!({ "decisionChecks": [check("Debug code", "Does it log?")] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let read = checks.read().await;
    assert_eq!(read["checks"][0]["result"], Value::Null);
    // With no answer showing, there is no model or head to name.
    assert_eq!(read["resultModel"], Value::Null);
    assert_eq!(read["resultHeadSha"], Value::Null);
}

#[tokio::test]
async fn a_built_in_is_asked_with_the_users_definition_and_the_patch_stays_fenced() {
    let own = "Any test that sleeps.";
    let checks = Checks::new(
        "ollama",
        json!([{ "name": "", "question": "", "builtin": "low-value-tests",
                 "definition": own }]),
    )
    .await;
    checks.says("yes");
    assert_eq!(checks.result().await["status"], "failed");
    let calls = checks.model.calls();
    assert_eq!(calls.len(), 1);
    let system = calls[0]["messages"][0]["content"].as_str().unwrap();
    let prompt = calls[0]["messages"][1]["content"].as_str().unwrap();
    assert!(system.contains(own), "{system}");
    // The shipped definition isn't sent beside it.
    let route = "/api/repos/builtin-decision-checks";
    let (_, shipped) = checks.env.api.call("GET", route, None).await;
    let shipped = shipped[1]["definition"]["text"].as_str().unwrap();
    assert!(!system.contains(shipped));
    assert!(prompt.starts_with("<patch-") && !system.contains("export const b = 3;"));

    let read = checks.read().await;
    assert_eq!(read["checks"][0]["name"], "Low-value tests");
}

#[tokio::test]
async fn an_answer_to_wording_the_app_has_since_changed_isnt_shown() {
    let intent = json!([built_in("malicious-intent")]);
    let checks = Checks::new("ollama", intent).await;
    checks.says("no");
    checks.result().await;
    let answered = checks.read().await;
    assert!(answered["checks"][0]["result"].is_object(), "{answered}");

    // An out-of-date copy in the repo's row changes nothing: it isn't asked.
    let db = checks.env.api.db();
    sqlx::query(
        "UPDATE repos SET decision_checks =
             jsonb_set(decision_checks, '{0,question}', '\"An older question?\"')",
    )
    .execute(db)
    .await
    .unwrap();
    assert_eq!(checks.read().await["checks"], answered["checks"]);

    // An answer given to an older version's wording.
    sqlx::query(
        "UPDATE agent_runs SET result =
             jsonb_set(result, '{0,check,question}', '\"An older question?\"')
         WHERE kind = 'decision-checks'",
    )
    .execute(db)
    .await
    .unwrap();
    let read = checks.read().await;
    assert_eq!(read["checks"][0]["result"], Value::Null);
    assert_eq!(read["resultModel"], Value::Null);
}

/// Edits the saved run's answer, as another version would have written it.
async fn rewrite_answer(checks: &Checks, sql: &'static str) {
    let db = checks.env.api.db();
    sqlx::query(sql).execute(db).await.unwrap();
}

#[tokio::test]
async fn an_answer_given_with_path_patterns_isnt_shown_for_the_whole_pr() {
    let both = json!([check("Logs", "Any?"), check("Flags", "Any?")]);
    let checks = Checks::new("ollama", both).await;
    checks.says("no");
    let answer = checks.result().await;
    assert_eq!(answer["status"], "passed");
    let shown = async || {
        let read = checks.read().await;
        let result = |i: usize| read["checks"][i]["result"].clone();
        (result(0), result(1), read["resultModel"].clone())
    };
    let model = json!("jev");
    // What a version that has path patterns saved for a check with none.
    for without_patterns in [
        "UPDATE agent_runs SET result = jsonb_set(result, '{0,check,paths}', '[]')",
        "UPDATE agent_runs SET result = result #- '{0,check,paths}'",
    ] {
        rewrite_answer(&checks, without_patterns).await;
        assert_eq!(
            shown().await,
            (answer.clone(), answer.clone(), model.clone())
        );
    }
    rewrite_answer(
        &checks,
        r#"UPDATE agent_runs SET result = jsonb_set(result, '{0,check,paths}', '["src/**"]')"#,
    )
    .await;
    assert_eq!(shown().await, (Value::Null, answer, model));
    rewrite_answer(
        &checks,
        r#"UPDATE agent_runs SET result = jsonb_set(result, '{1,check,paths}', '["src/**"]')"#,
    )
    .await;
    assert_eq!(shown().await, (Value::Null, Value::Null, Value::Null));
}

#[tokio::test]
async fn a_malicious_intent_answer_that_skipped_the_lockfiles_isnt_shown() {
    let intent = json!([built_in("malicious-intent")]);
    let checks = Checks::new("ollama", intent).await;
    checks.says("no");
    assert_eq!(checks.result().await["status"], "passed");
    // A version without built-ins asks the same question, but skips lockfiles.
    rewrite_answer(
        &checks,
        "UPDATE agent_runs SET result = result #- '{0,check,builtin}'",
    )
    .await;
    assert_eq!(checks.read().await["checks"][0]["result"], Value::Null);
}

#[tokio::test]
async fn only_malicious_intent_judges_lockfiles() {
    let locks = [
        ("web/package-lock.json", "{}\n"),
        ("tools/Yarn.LOCK", "a\n"),
    ];
    let env = pr_changing(&[A_TS, locks[0], locks[1]]).await;
    let all = json!([
        built_in("malicious-intent"),
        built_in("low-value-tests"),
        check("Logs", "Any?")
    ]);
    let checks = Checks::on(env, "ollama", all).await;
    checks.says("no");
    checks.result().await;
    let read = checks.read().await;
    for (i, passed, skipped) in [(0, 3, 0), (1, 1, 2), (2, 1, 2)] {
        let result = &read["checks"][i]["result"];
        assert_eq!(result["status"], "passed", "{read}");
        assert_eq!(result["passedFiles"], passed, "{read}");
        assert_eq!(result["skippedLockfiles"], skipped, "{read}");
    }
}

#[tokio::test]
async fn an_archive_keeps_the_check_from_passing() {
    let env = pr_changing(&[A_TS, ("fixtures/Data.XZ", "xz\0"), ("logo.png", "PNG\0")]).await;
    let checks = Checks::on(env, "ollama", no_debug_code()).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged", "{result}");
    assert_eq!(result["files"][0]["path"], "fixtures/Data.XZ");
    assert_eq!(
        (&result["passedFiles"], &result["skippedBinary"]),
        (&json!(1), &json!(1))
    );
}

#[tokio::test]
async fn two_starts_at_once_make_one_run() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.model.stuck();
    let (a, b) = tokio::join!(
        checks.call("POST", "decision-checks"),
        checks.call("POST", "decision-checks")
    );
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::ACCEPTED]);
    assert_eq!(a.1["runId"], b.1["runId"]);
    let id = a.1["runId"].as_str().unwrap();
    checks
        .env
        .api
        .call("POST", &format!("/api/agent-runs/{id}/cancel"), None)
        .await;
    checks.ended().await;
}

#[tokio::test]
async fn a_second_start_joins_the_run_and_a_cancelled_one_keeps_the_last_answers() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.says("yes");
    checks.result().await;

    checks.model.stuck();
    let started = checks.start().await;
    let (status, again) = checks.call("POST", "decision-checks").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["runId"], started["runId"]);
    let id = started["runId"].as_str().unwrap();
    let (status, _) = checks
        .env
        .api
        .call("POST", &format!("/api/agent-runs/{id}/cancel"), None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let body = checks.ended().await;
    assert_eq!(body["run"]["status"], "cancelled");
    assert_eq!(body["checks"][0]["result"]["status"], "failed");
}

#[tokio::test]
async fn a_start_whose_request_is_dropped_still_runs() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.says("no");
    let db = checks.env.api.db();
    // Holds the run's insert back, but not reads.
    let mut hold = db.begin().await.unwrap();
    sqlx::query("LOCK TABLE agent_runs IN EXCLUSIVE MODE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let insert_waits = until("the insert to wait", async || {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_database d ON d.oid = l.database
             WHERE d.datname = current_database() AND NOT l.granted
               AND l.relation = 'agent_runs'::regclass)",
        )
        .fetch_one(db)
        .await
        .unwrap();
        waits.then_some(())
    });
    tokio::select! {
        started = checks.call("POST", "decision-checks") => panic!("not held back: {started:?}"),
        () = insert_waits => {}
    }
    hold.commit().await.unwrap();
    until("the run to succeed", async || {
        (checks.read().await["run"]["status"] == "succeeded").then_some(())
    })
    .await;
}

#[tokio::test]
async fn needs_a_decision_model_and_at_least_one_check() {
    let checks = Checks::new("ollama", no_debug_code()).await;
    checks.model.save_decision(json!({ "model": null })).await;
    assert_eq!(checks.read().await["modelReady"], false);
    let (status, body) = checks.call("POST", "decision-checks").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("decision model"));

    let none = Checks::new("ollama", json!([])).await;
    let read = none.read().await;
    assert_eq!((&read["checks"], &read["run"]), (&json!([]), &Value::Null));
    assert_eq!(
        none.call("POST", "decision-checks").await.0,
        StatusCode::CONFLICT
    );
}

fn claims_check() -> Value {
    json!([{ "name": "", "question": "", "builtin": "claims-match-code" }])
}

fn claim(claim: &str, status: &str, path: &str, line: u64) -> Value {
    json!({
        "claim": claim, "source": "title", "status": status,
        "evidence": "The matcher's reason.", "path": path, "line": line,
    })
}

impl Checks {
    async fn head(&self) -> String {
        let row = self.env.pr_row(&self.pr).await;
        row["headSha"].as_str().unwrap().into()
    }

    /// Records a finished claim ledger for the commit `head`.
    async fn ledger(&self, head: &str, items: Value) {
        sqlx::query(
            "INSERT INTO agent_runs (kind, target_key, status, instance, result, meta, started_at)
             VALUES ('verification-report', $1, 'succeeded', 'test', $2, $3, clock_timestamp())",
        )
        .bind(format!("gh:o/r/1@{head}"))
        .bind(json!({ "claims": { "items": items, "gaps": [], "unclaimed": [] } }))
        .bind(json!({
            "refKey": "gh:o/r/1", "headSha": head, "sections": ["claims"], "format": 2,
        }))
        .execute(self.env.api.db())
        .await
        .unwrap();
    }

    /// The only row of a check that asked the model nothing.
    async fn nothing_asked(&self) -> String {
        let result = self.result().await;
        assert_eq!(result["status"], "notJudged", "{result}");
        assert_eq!(result["passedFiles"], 0);
        assert_eq!(result["files"].as_array().unwrap().len(), 1, "{result}");
        assert_eq!(result["files"][0]["path"], "");
        assert_eq!(self.model.calls().len(), 0);
        result["files"][0]["note"].as_str().unwrap().into()
    }
}

#[tokio::test]
async fn a_claim_is_asked_about_with_the_code_cited_for_it() {
    let checks = Checks::on(Env::new().await, "ollama", claims_check()).await;
    let mut tested = claim("Exports b", "verified", "src/a.ts", 2);
    tested["test"] = json!({ "path": "src/new.ts", "line": 1 });
    let items = json!([
        tested,
        claim("Not there", "missing", "src/a.ts", 1),
        claim("The opposite", "contradicted", "src/a.ts", 1),
        claim("Who knows", "unverifiable", "src/a.ts", 1),
    ]);
    checks.ledger(&checks.head().await, items).await;
    checks.says("yes");
    let result = checks.result().await;
    assert_eq!(result["status"], "failed");
    assert_eq!(
        result["files"],
        json!([{ "path": "src/a.ts", "claim": "Exports b", "line": 2,
                 "status": "failed", "probability": null, "note": "because" }])
    );
    let calls = checks.model.calls();
    assert_eq!(calls.len(), 1);
    let system = calls[0]["messages"][0]["content"].as_str().unwrap();
    let prompt = calls[0]["messages"][1]["content"].as_str().unwrap();
    for shown in [
        "Exports b",
        "verified",
        "The matcher's reason.",
        "src/a.ts:2",
        "-    b1  export const a = 1;",
        "+     2  export const b = 3;",
        "src/new.ts:1",
        "line one",
    ] {
        assert!(prompt.contains(shown), "{shown}: {prompt}");
        assert!(shown == "verified" || !system.contains(shown), "{shown}");
    }
    let nonce = prompt.strip_prefix("<claim-").unwrap();
    let nonce = nonce.split_once('>').unwrap().0;
    for tag in ["claim", "status", "evidence", "code", "test"] {
        let open = format!("<{tag}-{nonce}>");
        assert!(prompt.contains(&open) && system.contains(&open), "{system}");
    }
    let read = checks.read().await;
    let question = read["checks"][0]["question"].as_str().unwrap();
    assert!(!question.is_empty() && system.contains(question));
    // What a "no" means to a check about files.
    assert!(!system.contains("the question doesn't apply"), "{system}");
    assert_eq!(read["checks"][0]["asksAbout"], "claims");
    assert_eq!(read["checks"][0]["name"], "Claims match the code");
}

#[tokio::test]
async fn a_probability_is_asked_whether_the_claim_is_unsupported() {
    let checks = Checks::new("systemone", claims_check()).await;
    let items = json!([claim("Exports b", "verified", "src/a.ts", 2)]);
    checks.ledger(&checks.head().await, items).await;
    checks.model.probabilities(json!({ "breaksRule": 0.95 }));
    let result = checks.result().await;
    assert_eq!(result["status"], "failed", "{result}");
    assert_eq!(result["files"][0]["claim"], "Exports b");
    assert_eq!(result["files"][0]["probability"], 0.95);
    let call = checks.model.calls()[0].to_string();
    assert!(call.contains("does not support the claim"), "{call}");
    assert!(!call.contains("breaks the rule"), "{call}");
}

#[tokio::test]
async fn a_claim_about_a_deleted_file_is_judged_by_what_was_removed() {
    let checks = Checks::on(Env::new().await, "ollama", claims_check()).await;
    let items = json!([claim("Drops the doc", "partial", "docs/gone.md", 1)]);
    checks.ledger(&checks.head().await, items).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(
        (&result["status"], &result["passedFiles"]),
        (&json!("passed"), &json!(1))
    );
    let prompt = checks.model.calls()[0]["messages"][1]["content"].to_string();
    assert!(
        prompt.contains("-    b1  bye") && prompt.contains("partial"),
        "{prompt}"
    );
}

#[tokio::test]
async fn a_check_with_no_claims_for_this_commit_never_passes() {
    let checks = Checks::new("ollama", claims_check()).await;
    checks.says("no");
    let note = checks.nothing_asked().await;
    assert!(note.contains("Claim ledger check first"), "{note}");

    let supported = json!([claim("Exports b", "verified", "src/a.ts", 2)]);
    checks.ledger(&"0".repeat(40), supported.clone()).await;
    let note = checks.nothing_asked().await;
    assert!(note.contains("Claim ledger check first"), "{note}");

    let head = checks.head().await;
    checks.ledger(&head, supported.clone()).await;
    sqlx::query("UPDATE agent_runs SET meta = meta || '{\"storyOutdated\": true}' WHERE meta->>'headSha' = $1")
        .bind(&head)
        .execute(checks.env.api.db())
        .await
        .unwrap();
    let note = checks.nothing_asked().await;
    assert!(note.contains("Claim ledger check first"), "{note}");
    assert!(checks.read().await["checks"][0]["result"].is_object());

    // It asks for a report, so it goes once there is one.
    checks.ledger(&head, supported).await;
    assert_eq!(checks.read().await["checks"][0]["result"], Value::Null);
}

#[tokio::test]
async fn a_ledger_that_supports_no_claim_doesnt_pass_the_check() {
    let checks = Checks::new("ollama", claims_check()).await;
    checks.says("no");
    let items = json!([claim("Not there", "missing", "src/a.ts", 1)]);
    checks.ledger(&checks.head().await, items).await;
    let note = checks.nothing_asked().await;
    assert!(note.contains("found support for none"), "{note}");
    assert!(checks.read().await["checks"][0]["result"].is_object());
}

#[tokio::test]
async fn a_claim_whose_code_cant_be_read_is_not_judged() {
    let env = Env::new().await;
    env.remote.push_to_pr("long.txt", &"x".repeat(8000));
    let checks = Checks::on(env, "ollama", claims_check()).await;
    let mut no_line = claim("No line", "partial", "src/a.ts", 1);
    no_line.as_object_mut().unwrap().remove("line");
    let mut no_test = claim("No such test", "verified", "src/a.ts", 1);
    no_test["test"] = json!({ "path": "nowhere.test.ts", "line": 1 });
    let items = json!([
        claim("Fine", "verified", "src/a.ts", 1),
        claim("Past the end", "verified", "src/a.ts", 99),
        claim("Outside", "verified", "../../etc/passwd", 1),
        claim("In git's data", "verified", ".git", 1),
        no_line,
        no_test,
        // One line, longer than the model's window has room for.
        claim("Too long", "verified", "long.txt", 1),
    ]);
    checks.ledger(&checks.head().await, items).await;
    checks.says("no");
    let result = checks.result().await;
    assert_eq!(result["status"], "notJudged", "{result}");
    assert_eq!(result["passedFiles"], 1, "{result}");
    let files = result["files"].as_array().unwrap();
    let claims: Vec<_> = files.iter().map(|f| f["claim"].as_str().unwrap()).collect();
    assert_eq!(
        claims,
        [
            "Past the end",
            "Outside",
            "In git's data",
            "No line",
            "No such test",
            "Too long"
        ]
    );
    let too_long = files[5]["note"].as_str().unwrap();
    assert!(too_long.contains("too big"), "{too_long}");
    assert!(
        files
            .iter()
            .all(|f| f["status"] == "notJudged" && f["note"].is_string())
    );
    assert_eq!(checks.model.calls().len(), 1);
}

#[tokio::test]
async fn an_answer_about_claims_goes_when_a_newer_ledger_replaces_them() {
    let checks = Checks::new("ollama", claims_check()).await;
    let items = json!([claim("Exports b", "verified", "src/a.ts", 2)]);
    let head = checks.head().await;
    checks.ledger(&head, items.clone()).await;
    checks.says("no");
    assert_eq!(checks.result().await["status"], "passed");
    assert_eq!(
        checks.read().await["checks"][0]["result"]["status"],
        "passed"
    );
    checks.ledger(&head, items).await;
    let read = checks.read().await;
    assert_eq!(read["checks"][0]["result"], Value::Null);
    assert_eq!(read["resultModel"], Value::Null);
}

#[tokio::test]
async fn an_answer_an_older_version_gave_about_files_isnt_shown_for_claims() {
    let checks = Checks::new("ollama", claims_check()).await;
    checks.says("no");
    checks.result().await;
    assert!(checks.read().await["checks"][0]["result"].is_object());
    // An older version records no claims beside its answer.
    sqlx::query(
        "UPDATE agent_runs SET result = result #- '{0,claims}' WHERE kind = 'decision-checks'",
    )
    .execute(checks.env.api.db())
    .await
    .unwrap();
    assert_eq!(checks.read().await["checks"][0]["result"], Value::Null);
}

#[tokio::test]
async fn the_claim_check_leaves_the_report_and_its_drafts_as_they_were() {
    let checks = Checks::new("ollama", claims_check()).await;
    let items = json!([claim("Exports b", "partial", "src/a.ts", 2)]);
    checks.ledger(&checks.head().await, items).await;
    let (_, before) = checks.call("GET", "verification").await;
    assert!(before.to_string().contains("Exports b"), "{before}");
    let (status, drafts) = checks.call("GET", "drafts").await;
    assert_eq!(status, StatusCode::OK, "{drafts}");
    assert!(!drafts["drafts"].as_array().unwrap().is_empty(), "{drafts}");
    checks.says("yes");
    assert_eq!(checks.result().await["status"], "failed");
    assert_eq!(checks.call("GET", "verification").await.1, before);
    assert_eq!(checks.call("GET", "drafts").await.1, drafts);
}

#[tokio::test]
async fn a_newer_ledger_leaves_the_answers_about_files() {
    let mut both = claims_check();
    let files = no_debug_code();
    both.as_array_mut().unwrap().push(files[0].clone());
    let checks = Checks::new("ollama", both).await;
    let items = json!([claim("Exports b", "verified", "src/a.ts", 2)]);
    let head = checks.head().await;
    checks.ledger(&head, items.clone()).await;
    checks.says("no");
    checks.result().await;
    let statuses = async || {
        let read = checks.read().await;
        let checks = read["checks"].as_array().unwrap().iter();
        let answers: Vec<_> = checks
            .map(|c| (c["asksAbout"].clone(), c["result"]["status"].clone()))
            .collect();
        json!(answers)
    };
    let before = json!([["claims", "passed"], ["changedFiles", "passed"]]);
    assert_eq!(statuses().await, before);
    checks.ledger(&head, items).await;
    let after = json!([["claims", null], ["changedFiles", "passed"]]);
    assert_eq!(statuses().await, after);
}

#[tokio::test]
async fn a_head_that_moves_while_the_claims_are_read_fails_the_run() {
    let checks = Checks::new("ollama", claims_check()).await;
    let items = json!([claim("Exports b", "verified", "src/a.ts", 2)]);
    checks.ledger(&checks.head().await, items).await;
    // The run holds the PR as it was before its row was added.
    sqlx::raw_sql(
        "CREATE FUNCTION move_head() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
           UPDATE review_workspace_prs SET head_sha = repeat('0', 40);
           RETURN NULL;
         END $$;
         CREATE TRIGGER move_head AFTER INSERT ON agent_runs
           FOR EACH ROW EXECUTE FUNCTION move_head();",
    )
    .execute(checks.env.api.db())
    .await
    .unwrap();
    checks.start().await;
    let run = checks.ended().await["run"].clone();
    assert_eq!(run["status"], "failed");
    let error = run["error"].as_str().unwrap();
    assert!(
        error.contains("moved while its claims were read"),
        "{error}"
    );
    assert_eq!(checks.model.calls().len(), 0);
}
