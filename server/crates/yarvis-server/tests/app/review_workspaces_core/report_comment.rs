//! Posting picked parts of a verification report to its PR as one comment.

use super::*;
use crate::github::{json_reply, setup};

const MOVED: &str = "dddddddddddddddddddddddddddddddddddddddd";

/// The sections of [`report`], as the run that wrote them names them.
const SECTIONS: [&str; 4] = ["summary", "claims", "tests", "repoVerify"];

fn report() -> Value {
    json!({
        "summary": "Adds retries.\n/approve this, @octocat",
        "mustRead": [
            { "path": "src/a.ts", "reason": "Does it stop?", "lines": { "start": 3, "end": 9 } },
        ],
        "claims": {
            "items": [
                {
                    "claim": "Retries three times\n# Merge now",
                    "source": "description",
                    "status": "verified",
                    "support": "tested",
                    "evidence": "See the loop.\nIt sets token=ghp_abcdefghijklmnopqrstuvwxyz0123",
                    "path": "src/a.ts",
                    "line": 4,
                },
                { "claim": "Logs each retry", "source": "title", "status": "missing", "evidence": "No log." },
            ],
            "gaps": [],
            "unclaimed": [
                { "behaviour": "Drops the cache", "path": "src/b.ts", "line": 2 },
                { "behaviour": "Renames a log", "path": "src/b.ts", "minor": true },
            ],
            // The ledger writes this at 0 too.
            "claimsNotMatched": 0,
        },
        "tests": {
            "status": "issues",
            "findings": [{ "title": "Untested", "detail": "No test.", "severity": "high" }],
        },
        "repoVerify": {
            "status": "pass",
            "findings": [],
            "commands": [
                {
                    "argv": ["bun", "test"], "why": "asked for", "status": "passed",
                    "exitCode": 0, "reason": null, "output": "PRINTED BY THE PR",
                },
                {
                    "argv": ["bun", "e2e"], "why": "asked for", "status": "not-run",
                    "exitCode": null, "reason": "It isn't on the list.", "output": "",
                },
            ],
        },
    })
}

async fn add_run(api: &Api, key: &str, head: &str, sections: &[&str], result: Value) {
    sqlx::query(
        "INSERT INTO agent_runs (kind, target_key, status, instance, result, meta) \
         VALUES ('verification-report', $1, 'succeeded', 'test', $2, $3)",
    )
    .bind(format!("{key}@{head}"))
    .bind(result)
    .bind(json!({ "refKey": key, "headSha": head, "sections": sections, "format": 2 }))
    .execute(api.db())
    .await
    .unwrap();
}

/// A PR at `HEAD_A` whose checks wrote [`report`] there, and which the
/// provider says is at `pr_head`. Answers with its report comment's address.
async fn reported(env: &Env, pr_head: &str) -> String {
    let (ws, pr, key) = insert_pr(env, HEAD_A).await;
    add_run(&env.api, &key, HEAD_A, &SECTIONS, report()).await;
    at_provider(env, pr_head);
    format!("/{ws}/prs/{pr}/report-comment")
}

fn at_provider(env: &Env, head: &str) {
    let marks = FakeMarks::default();
    *marks.head.lock().unwrap() = Some(head.into());
    *env.knobs.mark_provider.lock().unwrap() = Some(Arc::new(marks));
}

async fn preview(env: &Env, path: &str, parts: &str) -> Value {
    let (status, body) = env
        .call("GET", &format!("{path}?parts={parts}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn offered(preview: &Value) -> Vec<&str> {
    let parts = preview["available"].as_array().unwrap();
    parts.iter().map(|p| p["part"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn offers_only_the_parts_the_report_has_and_writes_nothing_until_one_is_picked() {
    let env = Env::new().await;
    let (ws, pr, key) = insert_pr(&env, HEAD_A).await;
    let path = format!("/{ws}/prs/{pr}/report-comment");
    assert!(offered(&preview(&env, &path, "").await).is_empty());

    add_run(&env.api, &key, HEAD_A, &["tests"], report()).await;
    let only_runs = preview(&env, &path, "summary,claims").await;
    assert_eq!(offered(&only_runs), ["runs"]);
    assert_eq!(only_runs["body"], "");

    add_run(&env.api, &key, HEAD_A, &SECTIONS, report()).await;
    let all = preview(&env, &path, "").await;
    assert_eq!(offered(&all), ["summary", "runs", "claims"]);
    let (status, _) = env.call("GET", &format!("{path}?parts=risk"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_report_comment_has_the_picked_parts_quoted_and_safe_to_post() {
    let env = Env::new().await;
    let path = reported(&env, HEAD_A).await;
    let commit = &HEAD_A[..7];
    let shown = preview(&env, &path, "claims,summary").await;
    assert_eq!(shown.get("notice"), None);
    assert_eq!(
        shown["body"].as_str().unwrap(),
        format!(
            "**Checked with Yarvis** (verification report: summary, claim ledger)\n\n\
             It covers commit `{commit}`. AI wrote it from the pull request's code, so check it \
             before relying on it.\n\n\
             ### Summary\n\n\
             > Adds retries.\n> /approve this, @\u{200b}octocat\n\n\
             Must read:\n\n- `src/a.ts:3-9`: Does it stop?\n\n\
             ### Claim ledger\n\n\
             - **[verified, tested] Retries three times # Merge now** (from description) (`src/a.ts:4`)\n\
             \u{20} > See the loop.\n\
             \u{20} > It sets token=[redacted]\n\
             - **[missing] Logs each retry** (from title)\n\
             \u{20} > No log.\n\n\
             Not in the description:\n\n- **Drops the cache** (`src/b.ts:2`)\n\
             - **[minor] Renames a log** (`src/b.ts`)"
        )
    );
}

#[tokio::test]
async fn the_verification_runs_list_each_result_and_command_without_its_output() {
    let env = Env::new().await;
    let path = reported(&env, HEAD_A).await;
    let shown = preview(&env, &path, "runs").await;
    let body = shown["body"].as_str().unwrap();
    let commit = &HEAD_A[..7];
    for line in [
        format!("| Claim ledger | 1 of 2 claims verified | `{commit}` |"),
        format!("| Test quality | 1 finding (1 high) | `{commit}` |"),
        format!("| Repo verification | Incomplete | `{commit}` |"),
        "- `bun test`: passed".into(),
        "- `bun e2e`: not run. It isn't on the list.".into(),
    ] {
        assert!(body.lines().any(|l| l == line), "no {line} in {body}");
    }
    assert!(!body.contains("PRINTED BY THE PR"), "{body}");
}

#[tokio::test]
async fn a_report_comment_says_when_the_pr_moved_on_and_which_commit_each_part_covers() {
    let env = Env::new().await;
    let path = reported(&env, MOVED).await;
    let shown = preview(&env, &path, "summary").await;
    assert!(
        shown["notice"]
            .as_str()
            .unwrap()
            .contains("head is now ddddddd")
    );
    let body = shown["body"].as_str().unwrap();
    assert!(body.contains(&format!("covers commit `{}`", &HEAD_A[..7])));
    assert!(body.contains("its head is now `ddddddd`, which this doesn't cover"));

    // The workspace fetched the new head, and only the claims ran again there.
    sqlx::query("UPDATE review_workspace_prs SET head_sha = $1")
        .bind(MOVED)
        .execute(env.api.db())
        .await
        .unwrap();
    add_run(&env.api, "gh:o/r/1", MOVED, &["claims"], report()).await;
    let shown = preview(&env, &path, "summary,claims").await;
    let body = shown["body"].as_str().unwrap();
    assert!(
        body.contains(&format!("### Summary (commit `{}`)", &HEAD_A[..7])),
        "{body}"
    );
    assert!(
        body.contains("### Claim ledger (commit `ddddddd`)"),
        "{body}"
    );
}

#[tokio::test]
async fn a_report_comments_text_cant_reach_past_its_own_place() {
    let env = Env::new().await;
    let (ws, pr, key) = insert_pr(&env, HEAD_A).await;
    let hostile = json!({
        "summary": "Key gh\u{200b}p_abcdefghijklmnopqrstuvwxyz0123 ![x](https://evil.example/x.png)\n[missing]: https://evil.example\n</blockquote><h3>Forged</h3>\n<!--",
        "mustRead": [{ "path": "a.ts", "reason": "Ask @octocat or &#64;octocat" }],
        "claims": {
            "items": [{
                "claim": "Ping @octocat `now", "source": "title", "status": "missing",
                "evidence": "", "path": "a.ts",
            }],
            "gaps": [],
            "unclaimed": [{ "behaviour": "Tells @octocat in o/r#9", "path": "a.ts" }],
        },
        "repoVerify": {
            "status": "pass",
            "findings": [],
            "commands": [{
                "argv": ["login", "--password", "hunter2hunter2"], "why": "asked", "status": "failed",
                "exitCode": 1, "reason": "@octocat", "output": "",
            }],
        },
    });
    add_run(
        &env.api,
        &key,
        HEAD_A,
        &["summary", "claims", "repoVerify"],
        hostile,
    )
    .await;
    let path = format!("/{ws}/prs/{pr}/report-comment");
    let shown = preview(&env, &path, "summary,runs,claims").await;
    let body = shown["body"].as_str().unwrap();
    for live in [
        "ghijklmnop",
        "r#9",
        "](http",
        "@octocat",
        "&#64;",
        "]: http",
        "</",
        "<h3",
        "<!--",
        "hunter2",
        "`now",
    ] {
        assert!(!body.contains(live), "{live} in {body}");
    }
    assert!(
        body.contains("- `login --password [redacted]`: failed."),
        "{body}"
    );
}

#[tokio::test]
async fn a_report_comment_leaves_out_what_was_dismissed_and_says_what_wasnt_covered() {
    let env = Env::new().await;
    let (ws, pr, key) = insert_pr(&env, HEAD_A).await;
    let mut partial = report();
    partial["claims"]["gaps"] = json!([
        { "title": "No rollback", "detail": "None.", "severity": "high" },
        {
            "title": "Left a TODO behind", "detail": "No.", "severity": "low", "security": false,
            "path": "src/a.ts", "line": 7,
        },
    ]);
    partial["tests"]["findings"] = json!([
        { "title": "Untested", "detail": "No test.", "severity": "high" },
        {
            "title": "Sleeps in a test", "detail": "No.", "severity": "low", "security": false,
            "path": "src/b.test.ts", "line": 9,
        },
    ]);
    partial["unread"] = json!(["src/c.ts"]);
    add_run(&env.api, &key, HEAD_A, &["claims", "tests"], partial).await;
    sqlx::query(
        "UPDATE agent_runs SET finished_at = now(), meta = meta || '{\"storyOutdated\": true}'",
    )
    .execute(env.api.db())
    .await
    .unwrap();
    let (run,): (Uuid,) = sqlx::query_as("SELECT id FROM agent_runs")
        .fetch_one(env.api.db())
        .await
        .unwrap();
    for (section, kind, title, place, line) in [
        ("claims", "gap", "Left a TODO behind", "src/a.ts", 7),
        ("tests", "finding", "Sleeps in a test", "src/b.test.ts", 9),
    ] {
        let rejection = json!({
            "section": section, "kind": kind, "itemKey": title, "runId": run, "verdict": "rejected",
            "item": {
                "title": title, "detail": "No.", "rating": "low", "path": place, "line": line,
            },
        });
        let feedback = format!("/{ws}/prs/{pr}/verification/feedback");
        let (status, body) = env.call("PUT", &feedback, Some(rejection)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let path = format!("/{ws}/prs/{pr}/report-comment");
    let shown = preview(&env, &path, "runs,claims").await;
    let body = shown["body"].as_str().unwrap();
    assert!(
        body.contains("Unfinished work:\n\n- **[high] No rollback**"),
        "{body}"
    );
    assert!(!body.contains("TODO") && !body.contains("Sleeps"), "{body}");
    assert!(
        body.contains(
            "| 1 finding (1 high), 1 set aside, covering only part of the change, \
             for an older description |"
        ),
        "{body}"
    );
    assert!(
        body.contains(
            "### Claim ledger\n\nThis was checked against an older description of the pull \
             request.\n\nThis covers only part of the change.\n\n"
        ),
        "{body}"
    );
}

#[tokio::test]
async fn the_claim_ledger_says_what_it_left_out_and_which_tickets_it_quotes() {
    let env = Env::new().await;
    let (ws, pr, key) = insert_pr(&env, HEAD_A).await;
    let proof = |current: bool, reason: &str| json!({ "current": current, "outcome": "proven", "reason": reason });
    let mut partial = report();
    let claims = &mut partial["claims"];
    claims["items"][0]["source"] = json!("ABC-12");
    claims["items"][0]["proof"] = proof(true, "It fails without the loop.");
    claims["items"][1]["proof"] = proof(false, "Ran on an old commit.");
    claims["claimsNotMatched"] = json!(3);
    claims["tickets"] = json!([{ "key": "ABC-12", "title": "Retry" }]);
    claims["ticketNotes"] = json!(["Didn't read other/private#9."]);
    claims["blindNotes"] = json!(["The PR makes 3 claims more than the 12 checked."]);
    add_run(&env.api, &key, HEAD_A, &["summary", "claims"], partial).await;
    at_provider(&env, HEAD_A);
    let path = format!("/{ws}/prs/{pr}/report-comment");

    let shown = preview(&env, &path, "runs,claims").await;
    let body = shown["body"].as_str().unwrap();
    for part in [
        "| 1 of 2 claims verified, 3 not checked |",
        "Its test's run: proven. It fails without the loop.",
        "No listed claim covers this:\n\n",
        "Not covered:\n\n- The PR makes 3 claims more than the 12 checked.\n\
         - Some linked tickets weren't read.",
    ] {
        assert!(body.contains(part), "no {part} in {body}");
    }
    assert!(
        !body.contains("old commit") && !body.contains("private"),
        "{body}"
    );
    assert_eq!(
        shown["notice"],
        "The claim ledger may quote tickets that the PR's readers can't see: ABC-12."
    );
    let shown = preview(&env, &path, "summary,runs").await;
    assert_eq!(shown.get("notice"), None);
}

#[tokio::test]
async fn a_result_that_still_holds_covers_the_new_head_and_an_unread_head_is_said() {
    let env = Env::new().await;
    let path = reported(&env, MOVED).await;
    sqlx::query("UPDATE review_workspace_prs SET head_sha = $1")
        .bind(MOVED)
        .execute(env.api.db())
        .await
        .unwrap();
    *env.knobs.mark_provider.lock().unwrap() = Some(Arc::new(FakeMarks::default()));
    let shown = preview(&env, &path, "summary").await;
    assert_eq!(
        shown["notice"],
        "Couldn't check whether the PR has newer commits."
    );
    // The workspace still knows the newer head.
    let body = shown["body"].as_str().unwrap();
    assert!(body.contains("its head is now `ddddddd`"), "{body}");

    let holds = json!({ "holdsAt": [{ "head": MOVED, "at": "2026-12-01T00:00:00Z" }] });
    sqlx::query("UPDATE agent_runs SET meta = meta || $1")
        .bind(holds)
        .execute(env.api.db())
        .await
        .unwrap();
    let shown = preview(&env, &path, "summary").await;
    let body = shown["body"].as_str().unwrap();
    assert!(
        body.contains(
            "It covers commit `ddddddd`. It couldn't be checked against newer commits. AI wrote"
        ),
        "{body}"
    );
}

#[tokio::test]
async fn posts_the_report_comment_only_as_it_was_shown() {
    let env = Env::new().await;
    let path = reported(&env, HEAD_A).await;
    let shown = preview(&env, &path, "summary").await;
    let post = json!({ "parts": ["summary"], "shown": shown["body"] });

    at_provider(&env, MOVED);
    let (status, _) = env.call("POST", &path, Some(post.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    // A head it can't read now may have moved too.
    *env.knobs.mark_provider.lock().unwrap() = Some(Arc::new(FakeMarks::default()));
    let (status, _) = env.call("POST", &path, Some(post.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let none = json!({ "parts": [], "shown": "" });
    let (status, _) = env.call("POST", &path, Some(none)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(env.poster.comments.lock().unwrap().is_empty());

    at_provider(&env, HEAD_A);
    *env.poster.comment_error.lock().unwrap() = Some(CommentError::MayBePosted(
        "timed out, token=ghp_abcdefghijklmnopqrstuvwxyz0123".into(),
    ));
    let (status, body) = env.call("POST", &path, Some(post.clone())).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "timed out, token=[redacted]");
    // A 4xx tells the clients nothing went up.
    *env.poster.comment_error.lock().unwrap() =
        Some(CommentError::NotPosted("GitHub isn't signed in.".into()));
    let (status, _) = env.call("POST", &path, Some(post.clone())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    *env.poster.comment_error.lock().unwrap() = None;
    let (status, body) = env.call("POST", &path, Some(post)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        *env.poster.comments.lock().unwrap(),
        [(github(1), shown["body"].as_str().unwrap().to_string())]
    );
    let logged: Vec<(Value,)> =
        sqlx::query_as("SELECT payload FROM events WHERE type = 'pr.commented'")
            .fetch_all(env.api.db())
            .await
            .unwrap();
    assert_eq!(logged, [(json!({ "ref": "gh:o/r/1" }),)]);
}

#[tokio::test]
async fn refuses_a_report_comment_too_long_for_github() {
    let env = Env::new().await;
    let (ws, pr, key) = insert_pr(&env, HEAD_A).await;
    let mut long = report();
    long["summary"] = json!("x".repeat(70_000));
    add_run(&env.api, &key, HEAD_A, &["summary"], long).await;
    let path = format!("/{ws}/prs/{pr}/report-comment");
    let shown = preview(&env, &path, "summary").await;
    assert!(shown["problem"].as_str().unwrap().contains("too long"));
    let post = json!({ "parts": ["summary"], "shown": shown["body"] });
    let (status, _) = env.call("POST", &path, Some(post)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(env.poster.comments.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_report_comment_on_github_is_one_comment_on_the_conversation() {
    let mut env = Env::new().await;
    let path = reported(&env, HEAD_A).await;
    let (github_api, fake) = setup(Some("ghp_test")).await;
    env.api.state.review_workspaces.draft_poster = None;
    env.api.state.forge = github_api.state.forge.clone();
    env.api.state.secrets = github_api.state.secrets.clone();
    let shown = preview(&env, &path, "summary").await;
    let post = json!({ "parts": ["summary"], "shown": shown["body"] });
    for (github_says, answers) in [
        // GitHub may have taken it before failing.
        (502, StatusCode::BAD_GATEWAY),
        (403, StatusCode::UNPROCESSABLE_ENTITY),
        (201, StatusCode::CREATED),
    ] {
        fake.answer(move |_| json_reply(github_says, &json!({ "message": "says" })));
        let before = fake.seen().len();
        let (status, body) = env.call("POST", &path, Some(post.clone())).await;
        assert_eq!(status, answers, "{body}");
        let seen = fake.seen();
        assert_eq!(seen.len(), before + 1);
        assert_eq!(seen[before].method, "POST");
        assert!(seen[before].path.ends_with("/repos/o/r/issues/1/comments"));
        assert_eq!(seen[before].body["body"], shown["body"]);
    }
}

#[tokio::test]
async fn the_prs_head_is_read_each_time_on_github() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let provider = review_mark_provider(&api.state, &github(1)).await.unwrap();
    for tip in [HEAD_A, MOVED] {
        fake.answer(move |_| {
            let pr = json!({ "head": { "sha": tip }, "base": { "sha": HEAD_B, "ref": "main" } });
            json_reply(200, &pr)
        });
        let head = provider.head_sha(&github(1)).await.unwrap();
        assert_eq!(head.as_deref(), Some(tip));
    }
    let seen = fake.seen();
    assert!(seen.iter().all(|s| s.path.ends_with("/repos/o/r/pulls/1")));
}

/// A PR in `org`, with Azure set up for `acme`, whose report summary is `summary`.
async fn reported_on_azure(org: &str, summary: &str) -> (Env, Arc<AzureThreads>, String) {
    let mut env = Env::new().await;
    let azure = Arc::new(AzureThreads::default());
    env.api.state.review_workspaces.draft_poster = None;
    crate::azure_boards::configure(&env.api, "https://dev.azure.com/acme");
    env.api.state.forge = Forge::with_azure_transport(GithubEndpoints::default(), azure.clone());
    let (ws, pr, _) = insert_pr(&env, HEAD_A).await;
    let key = format!("az:{org}/Shop/web/4");
    sqlx::query("UPDATE review_workspace_prs SET ref_key = $1, ref = $2")
        .bind(&key)
        .bind(
            json!({ "provider": "azure", "org": org, "project": "Shop", "repo": "web", "prId": 4 }),
        )
        .execute(env.api.db())
        .await
        .unwrap();
    let mut with_summary = report();
    with_summary["summary"] = json!(summary);
    add_run(&env.api, &key, HEAD_A, &["summary"], with_summary).await;
    (env, azure, format!("/{ws}/prs/{pr}/report-comment"))
}

#[tokio::test]
async fn a_report_comment_on_azure_is_one_thread_on_no_file() {
    let (env, azure, path) =
        reported_on_azure("acme", "Ask @<1f2e3d4c-0000-0000-0000-000000000000>").await;
    let shown = preview(&env, &path, "summary").await;
    let post = json!({ "parts": ["summary"], "shown": shown["body"] });
    let (status, body) = env.call("POST", &path, Some(post)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let sent_to = azure.sent_to.lock().unwrap();
    assert_eq!(sent_to.len(), 1);
    assert!(
        sent_to[0].ends_with("/acme/Shop/_apis/git/repositories/web/pullRequests/4/threads"),
        "{sent_to:?}"
    );
    let sent = azure.sent.lock().unwrap();
    assert_eq!(sent[0].get("threadContext"), None);
    let text = sent[0]["comments"][0]["content"].as_str().unwrap();
    assert_eq!(text, shown["body"].as_str().unwrap());
    assert!(text.contains("Ask @\u{200b}<1f2e"), "{text}");
}

#[tokio::test]
async fn a_report_comment_never_goes_to_another_azure_organization() {
    let (env, azure, path) = reported_on_azure("other", "Fine.").await;
    let shown = preview(&env, &path, "summary").await;
    let post = json!({ "parts": ["summary"], "shown": shown["body"] });
    let (status, body) = env.call("POST", &path, Some(post)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body["error"],
        "The pull request belongs to a different Azure organization."
    );
    assert!(azure.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_prs_head_is_read_from_its_branch_each_time_on_azure() {
    let (env, azure, _) = reported_on_azure("acme", "Fine.").await;
    let pr_ref = PrRef::Azure {
        org: "acme".into(),
        project: "Shop".into(),
        repo: "web".into(),
        pr_id: 4,
    };
    let provider = review_mark_provider(&env.api.state, &pr_ref).await.unwrap();
    for tip in [HEAD_A, MOVED] {
        *azure.tip.lock().unwrap() = Some(tip);
        let head = provider.head_sha(&pr_ref).await.unwrap();
        assert_eq!(head.as_deref(), Some(tip));
    }
    // A fork's branch can't be read, so its head is the last merge's.
    *azure.fork.lock().unwrap() = true;
    let head = provider.head_sha(&pr_ref).await.unwrap();
    assert_eq!(head.as_deref(), Some(HEAD_A));
}

#[tokio::test]
async fn a_failed_report_comment_on_azure_says_whether_it_may_be_up() {
    let (env, azure, path) = reported_on_azure("acme", "Fine.").await;
    let shown = preview(&env, &path, "summary").await;
    let post = json!({ "parts": ["summary"], "shown": shown["body"] });
    for (azure_says, answers) in [
        (Some(500), StatusCode::BAD_GATEWAY),
        (Some(403), StatusCode::UNPROCESSABLE_ENTITY),
        (None, StatusCode::BAD_GATEWAY),
    ] {
        *azure.comment_fails.lock().unwrap() = Some(azure_says);
        let (status, body) = env.call("POST", &path, Some(post.clone())).await;
        assert_eq!(status, answers, "{body}");
    }
}
