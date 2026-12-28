use std::fs;

use super::*;
use crate::features::agent_runs::service::RunActivity;
use crate::features::review_workspaces::agent_context::VERIFICATION_CONTEXT_DIR_PREFIX;
use crate::features::review_workspaces::git::fixture::sh;
use crate::features::review_workspaces::patch_files::{PatchText, WriteOptions, write_patch_files};
use crate::features::review_workspaces::verification::answer::MAX_BEHAVIOURS;
use crate::features::review_workspaces::verification::blind_side::READER;

/// Stands for the PR's own account of itself, wherever it can be written down.
const MARK: &str = "BECAUSE-WE-SAID-SO";

const CODE: &str = "// BECAUSE-WE-SAID-SO\nexport const limit = 10;\nexport function send() {\n  retry(limit); // BECAUSE-WE-SAID-SO\n}\n";
const TEST: &str = "test('send', () => {\n  expect(send()).toBe(true);\n});\n";

/// An added file, read as git shows it.
fn added(path: &str, text: &str) -> PatchSource {
    let lines: Vec<String> = text.lines().map(|l| format!("+{l}\n")).collect();
    let text = PatchText {
        patch: format!(
            "diff --git a/{path} b/{path}\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@ {MARK}\n{}",
            lines.len(),
            lines.concat()
        ),
        complete: true,
        ..PatchText::default()
    };
    PatchSource {
        path: path.into(),
        old_path: None,
        status: "added".into(),
        additions: lines.len() as u64,
        deletions: 0,
        binary: false,
        unavailable: None,
        skim: None,
        marked_by_pr: false,
        read: Arc::new(move || {
            let text = text.clone();
            Box::pin(async move { Ok(text) })
        }),
    }
}

/// A ledger over a checkout whose author wrote [`MARK`] everywhere but in the code.
async fn ledger() -> (tempfile::TempDir, Ledger) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let files = [
        ("src/send.ts", CODE),
        ("src/send.test.ts", TEST),
        ("run.zig", "// left in\nrun();\n"),
        ("README.md", MARK),
        ("AGENTS.md", MARK),
        ("CHANGELOG.md", MARK),
        (".claude/skills/a/SKILL.md", MARK),
        (".cursorrules", MARK),
    ];
    for (path, text) in files {
        let file = repo.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    sh(&repo, &["init", "-q", "-b", MARK]);
    sh(&repo, &["add", "-A"]);
    sh(&repo, &["commit", "-q", "-m", MARK]);

    let sources: Vec<PatchSource> = files[..4].iter().map(|(p, t)| added(p, t)).collect();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    let index = write_patch_files(&real, sources.clone(), WriteOptions::new("diff"))
        .await
        .unwrap();
    let citations = Arc::new(Citations::new(&repo, &real, &index));
    let story = format!("Title: {MARK}");
    let ledger = Ledger::prepare(dir.path(), &repo, sources, "abc", &story, citations)
        .await
        .unwrap();
    (dir, ledger)
}

fn files_in(dir: &Path) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.path().is_dir() {
            let inside = files_in(&entry.path()).into_iter();
            found.extend(inside.map(|(path, text)| (format!("{name}/{path}"), text)));
        } else {
            found.push((name, fs::read_to_string(entry.path()).unwrap()));
        }
    }
    found.sort();
    found
}

/// Everything a blind reader is given: its prompts and every file in the
/// folders it is held to. A file added to either has to be added here, and
/// must say nothing the PR's author wrote about the change.
#[tokio::test]
async fn a_blind_reader_is_given_nothing_the_pr_says_about_itself() {
    let (_dir, ledger) = ledger().await;
    let parts = ledger.parts();
    let readers: Vec<&RunPart> = parts
        .iter()
        .filter(|p| p.agent.as_deref() == Some(READER))
        .collect();
    assert_eq!(readers.len(), 1);
    for reader in readers {
        let own = reader.own.as_ref().unwrap();
        assert_eq!(own.cwd, ledger.blind.checkout());
        assert_eq!(own.add_dirs, [ledger.blind.context()]);
        let numbers = [
            "SUMMARY_WORDS",
            "MUST_READ_MAX",
            "MUST_READ_FLAGS_MAX",
            "READ_BUDGET_KB",
        ];
        for line in reader.prompt.lines() {
            let (key, value) = line.split_once('=').unwrap();
            assert!(
                line == format!("REVIEW_CONTEXT={}", ledger.blind.context())
                    || line == "GROUP=1"
                    || (numbers.contains(&key) && value.parse::<u64>().is_ok()),
                "{line}"
            );
        }
    }
    let checkout = files_in(Path::new(&ledger.blind.checkout()));
    let context = files_in(Path::new(&ledger.blind.context()));
    let names = |files: &[(String, String)]| -> Vec<String> {
        files.iter().map(|(name, _)| name.clone()).collect()
    };
    assert_eq!(
        names(&checkout),
        ["run.zig", "src/send.test.ts", "src/send.ts"]
    );
    assert_eq!(
        names(&context),
        [
            "groups/1.md",
            "index.md",
            "patches/run.zig.diff",
            "patches/src/send.test.ts.diff",
            "patches/src/send.ts.diff",
        ]
    );
    for (name, text) in checkout.iter().chain(&context) {
        assert!(!text.contains(MARK), "{name}: {text}");
    }
}

#[tokio::test]
async fn the_lister_is_given_only_the_prs_text() {
    let (_dir, ledger) = ledger().await;
    let lister = &ledger.parts()[0];
    let own = lister.own.as_ref().unwrap();
    assert_eq!(lister.prompt, format!("REVIEW_CONTEXT={}", own.cwd));
    assert!(own.add_dirs.is_empty());
    let files = files_in(Path::new(&own.cwd));
    assert_eq!(files, [("pr.md".to_string(), format!("Title: {MARK}"))]);
}

#[tokio::test]
async fn the_folders_go_with_the_ledger_and_a_crashs_leftovers_are_swept_by_name() {
    let (_dir, ledger) = ledger().await;
    let root = ledger.blind.folder_outside_readers("");
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with(VERIFICATION_CONTEXT_DIR_PREFIX));
    drop(ledger);
    let within = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while root.exists() {
        assert!(
            std::time::Instant::now() < within,
            "the folders are still there"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

fn claims(texts: &[&str]) -> Value {
    let claims: Vec<Value> = texts
        .iter()
        .map(|t| json!({ "claim": t, "source": "title" }))
        .collect();
    json!({ "claims": claims })
}

fn behaviour(text: &str, line: u64, quote: &str) -> Value {
    json!({ "behaviour": text, "path": "src/send.ts", "line": line, "quote": quote, "minor": false })
}

/// A verdict on `id` citing line 4 of the code, and line 2 of the test.
fn verdict(id: &str, status: &str) -> Value {
    json!({
        "id": id, "status": status, "evidence": "e",
        "path": "src/send.ts", "line": 4, "quote": "retry(limit);",
        "testPath": "src/send.test.ts", "testLine": 2, "testQuote": "expect(send()).toBe(true);",
        "behaviours": [],
    })
}

/// [`verdict`] with some fields changed.
fn verdict_with(id: &str, status: &str, changes: Value) -> Value {
    let mut verdict = verdict(id, status);
    for (key, value) in changes.as_object().unwrap() {
        verdict[key] = value.clone();
    }
    verdict
}

fn settle(ledger: &Ledger, answers: &[Value]) -> (Value, ReportAudit) {
    let mut audit = ReportAudit::default();
    let settled = ledger.settle(answers, &mut audit);
    (settled, audit)
}

#[tokio::test]
async fn a_claim_is_only_as_well_supported_as_the_lines_it_cites() {
    let (_dir, ledger) = ledger().await;
    let no_test = json!({ "testQuote": "expect(send()).toBe(false);" });
    let no_line = json!({ "quote": "retryForever();" });
    let no_file = json!({ "path": "src/none.ts" });
    let said = |support: &str| json!({ "support": support, "testPath": null });
    let expected = [
        (verdict("C1", "verified"), "verified", "tested"),
        (
            verdict_with("C2", "verified", no_test),
            "verified",
            "argued",
        ),
        // Whatever the agent calls it, the lines decide, and no run has proved anything.
        (
            verdict_with("C3", "verified", said("proved")),
            "verified",
            "argued",
        ),
        (
            verdict_with("C4", "verified", said("unverified")),
            "verified",
            "argued",
        ),
        (
            verdict_with("C5", "verified", no_line.clone()),
            "unverifiable",
            "unverified",
        ),
        (
            verdict_with("C6", "verified", no_file.clone()),
            "unverifiable",
            "unverified",
        ),
        // A problem still needs an answer when its place is wrong.
        (
            verdict_with("C7", "partial", no_line),
            "partial",
            "unverified",
        ),
        (
            verdict_with("C8", "contradicted", no_file),
            "contradicted",
            "unverified",
        ),
        (verdict("C9", "contradicted"), "contradicted", "argued"),
        (verdict("C10", "missing"), "missing", "unverified"),
    ];
    let texts: Vec<String> = (1..=11).map(|i| format!("claim {i}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let verdicts: Vec<&Value> = expected.iter().map(|(v, ..)| v).collect();
    let answers = [
        claims(&texts),
        json!({ "behaviours": [] }),
        json!({ "claims": verdicts, "gaps": [] }),
    ];
    let (settled, audit) = settle(&ledger, &answers);
    let items = list(&settled, "items");
    for (item, (verdict, status, support)) in items.iter().zip(&expected) {
        assert_eq!(
            (&item["status"], &item["support"]),
            (&json!(status), &json!(support)),
            "{verdict}"
        );
        assert_eq!(
            item.get("test").is_some(),
            *support == "tested",
            "{verdict}"
        );
    }
    assert_eq!(items[0]["line"], 4);
    assert_eq!(
        items[0]["test"],
        json!({ "path": "src/send.test.ts", "line": 2 })
    );
    assert_eq!(items[6].get("line"), None);
    // The matcher said nothing about the last one.
    assert_eq!(items[10]["status"], "unverifiable");
    assert_eq!(settled["claimsNotMatched"], 1);
    assert_eq!(
        audit.unplaced_claims,
        ["claim 5", "claim 6", "claim 7", "claim 8"]
    );
}

#[tokio::test]
async fn only_a_claim_that_holds_accounts_for_behaviour_and_shows_it() {
    let (_dir, ledger) = ledger().await;
    let first = [
        claims(&["Retries", "Audits", "Is fast", "Limits", "Waits"]),
        json!({ "behaviours": [
            behaviour("Sending retries", 4, "retry(limit);"),
            behaviour("The limit is ten", 2, "export const limit = 10;"),
            behaviour("Sending is exported", 3, "export function send() {"),
            behaviour("The limit is exported", 2, "export const limit = 10;"),
            behaviour("The limit is a number", 2, "export const limit = 10;"),
        ] }),
    ];
    let tied = |ids: Value| json!({ "behaviours": ids });
    let nowhere = json!({ "behaviours": ["B4"], "quote": "retryForever();" });
    let matched = json!({ "claims": [
        verdict_with("C1", "verified", tied(json!(["B1", "B9"]))),
        verdict_with("C2", "missing", tied(json!(["B2"]))),
        verdict_with("C3", "contradicted", tied(json!(["B3"]))),
        // It becomes unverifiable, since its line isn't there.
        verdict_with("C4", "verified", nowhere),
        verdict_with("C5", "partial", tied(json!(["B1", "B5"]))),
    ], "gaps": [] });
    let answers = [first.as_slice(), &[matched]].concat();
    let (settled, _) = settle(&ledger, &answers);
    let texts = |of: &Value, key: &str| -> Vec<String> {
        let items = list(of, key).iter();
        items
            .map(|b| b["behaviour"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        texts(&settled, "unclaimed"),
        [
            "The limit is ten",
            "Sending is exported",
            "The limit is exported"
        ]
    );
    let items = list(&settled, "items");
    assert_eq!(
        items[0]["behaviours"],
        json!([{ "behaviour": "Sending retries", "path": "src/send.ts", "line": 4 }])
    );
    for problem in &items[1..4] {
        assert_eq!(problem.get("behaviours"), None);
    }
    // Shown once, under the first claim that has it.
    assert_eq!(texts(&items[4], "behaviours"), ["The limit is a number"]);
}

#[tokio::test]
async fn only_an_exact_repeat_is_merged_and_the_rest_dropped_is_counted() {
    let (_dir, ledger) = ledger().await;
    let elsewhere =
        json!({ "behaviour": "Deletes", "path": "src/none.ts", "line": 1, "quote": "x" });
    let mut lost = behaviour("Removes the retry limit check", 3, "log(send);");
    lost["minor"] = json!(true);
    let first = behaviour("Removes the user limit check", 4, "retry(limit);");
    let answers = [
        claims(&[]),
        json!({ "behaviours": [
            first,
            behaviour("Removes the team limit check", 4, "retry(limit);"),
            lost,
            elsewhere,
        ] }),
        // A follow-up pass repeating the first.
        json!({ "behaviours": [first] }),
        json!({ "claims": [], "gaps": [] }),
    ];
    let file = ledger.file(&answers[..3]);
    assert!(
        file.contains(r#""id":"B3""#) && !file.contains(r#""id":"B4""#),
        "{file}"
    );
    let (settled, audit) = settle(&ledger, &answers);
    assert_eq!(
        settled["unclaimed"],
        json!([
            { "behaviour": "Removes the user limit check", "path": "src/send.ts", "line": 4 },
            { "behaviour": "Removes the team limit check", "path": "src/send.ts", "line": 4 },
            // Its quote isn't there, so it keeps only its file.
            { "behaviour": "Removes the retry limit check", "path": "src/send.ts", "minor": true },
        ])
    );
    assert_eq!(
        settled["blindNotes"],
        json!(["The blind reader listed 1 behaviour in files that aren't there."])
    );
    assert_eq!(audit.unplaced_behaviours, ["Deletes"]);
}

#[tokio::test]
async fn what_is_past_a_limit_is_left_out_and_counted() {
    let (_dir, ledger) = ledger().await;
    let texts: Vec<String> = (1..=MAX_CLAIMS + 2).map(|i| format!("claim {i}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let behaviours: Vec<Value> = (0..=MAX_BEHAVIOURS)
        .map(|i| behaviour(&format!("behaviour {i}"), 4, "retry(limit);"))
        .collect();
    let answers = [
        claims(&texts),
        json!({ "behaviours": behaviours }),
        json!({ "claims": [verdict("C1", "verified")], "gaps": [] }),
    ];
    let (settled, _) = settle(&ledger, &answers);
    assert_eq!(list(&settled, "items").len(), MAX_CLAIMS);
    assert_eq!(list(&settled, "unclaimed").len(), MAX_BEHAVIOURS);
    // Two left out, and all but one of the rest passed over.
    assert_eq!(settled["claimsNotMatched"], MAX_CLAIMS + 1);
    assert_eq!(
        settled["blindNotes"],
        json!([
            "The PR makes 2 claims more than the 12 checked.",
            "The blind reader listed 1 behaviour more than there is room for.",
        ])
    );
}

#[tokio::test]
async fn the_report_says_what_wasnt_read_blind() {
    let (_dir, ledger) = ledger().await;
    let notes = ledger.blind.blind_notes(&RunActivity::default());
    assert_eq!(
        notes,
        [
            "Comments couldn't be removed for the blind reader from run.zig.",
            "The blind reader didn't finish reading run.zig, src/send.test.ts, src/send.ts.",
        ]
    );
    // Said once: a reader that failed has read nothing.
    let answers = [
        claims(&[]),
        json!({ "behaviours": [] }),
        json!({ "claims": [], "gaps": [] }),
    ];
    assert_eq!(settle(&ledger, &answers).0["blindNotes"], json!([]));
}

#[tokio::test]
async fn removing_the_folders_waits_until_they_are_gone() {
    let (_dir, ledger) = ledger().await;
    let folder = ledger.blind.folder_outside_readers("");
    assert!(folder.exists());
    ledger.blind.remove().await;
    assert!(!folder.exists());
}

#[tokio::test]
async fn a_verified_claim_gets_a_test_to_run_only_when_it_names_the_one_it_cites() {
    let (_dir, ledger) = ledger().await;
    let named = |name: &str| json!({ "testName": name, "testReason": "Fails unless it sends", "keepsBehaviour": true });
    let answers = [
        claims(&["a", "b", "c", "d", "e"]),
        json!({ "behaviours": [] }),
        json!({ "claims": [
            verdict_with("C1", "verified", named("send")),
            verdict_with("C2", "verified", named("retries")),
            verdict_with("C3", "verified", named("--config=x")),
            verdict_with("C4", "partial", named("send")),
            verdict("C5", "verified"),
        ], "gaps": [] }),
    ];
    let (settled, _) = settle(&ledger, &answers);
    assert_eq!(
        settled["items"][0]["proofTest"],
        json!({
            "name": "send", "reason": "Fails unless it sends", "keepsBehaviour": true,
        })
    );
    for i in 1..5 {
        assert_eq!(settled["items"][i].get("proofTest"), None, "C{}", i + 1);
    }
}
