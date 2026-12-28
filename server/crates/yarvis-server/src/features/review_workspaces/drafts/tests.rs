use serde_json::json;

use super::*;

fn finding(title: &str, line: i64) -> Value {
    json!({
        "title": title,
        "detail": format!("Why {title} matters"),
        "severity": "medium",
        "path": "src/a.ts",
        "line": line,
    })
}

fn check_with(findings: Vec<Value>) -> Value {
    json!({ "verdict": "concerns", "findings": findings })
}

fn report(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn drafts_every_item_that_cites_a_line_labelled_with_its_source() {
    let report = report(json!({
        "summary": "s",
        "mustRead": [{ "path": "src/a.ts", "reason": "r", "flags": [{ "note": "Inverted branch", "line": 3 }] }],
        "risk": {
            "level": "medium",
            "concerns": [
                { "title": "Auth bypass", "detail": "d", "path": "src/b.ts", "line": 9 },
                { "title": "No line", "detail": "d", "path": "src/b.ts" },
            ],
        },
        "claims": {
            "items": [
                { "claim": "Adds retry", "source": "title", "status": "missing", "evidence": "e", "path": "src/c.ts", "line": 1 },
                { "claim": "Done", "source": "title", "status": "verified", "evidence": "e", "path": "src/c.ts", "line": 2 },
            ],
            "gaps": [finding("TODO left", 7)],
        },
        "tests": check_with(vec![finding("Untested path", 12)]),
    }));
    let made: Vec<(String, String, i32, String)> = verification_drafts(&report)
        .into_iter()
        .map(|d| (d.label, d.path, d.line, d.title))
        .collect();
    let expected = [
        ("Looks off", "src/a.ts", 3, "Inverted branch"),
        ("Risk", "src/b.ts", 9, "Auth bypass"),
        ("Claim missing", "src/c.ts", 1, "Adds retry"),
        ("Unfinished work", "src/a.ts", 7, "TODO left"),
        ("Test quality", "src/a.ts", 12, "Untested path"),
    ]
    .map(|(l, p, n, t)| (l.to_string(), p.to_string(), n, t.to_string()));
    assert_eq!(made, expected);
}

#[test]
fn drafts_a_problem_several_sections_reported_once() {
    let mut bug = finding("Blocked turn scores 0", 237);
    bug["alsoIn"] = json!(["gaps", "concerns"]);
    let report = report(json!({
        "claims": {
            "items": [
                { "claim": "Blocked turns are skipped", "source": "description", "status": "partial", "evidence": "e", "path": "src/a.ts", "line": 248, "coveredBy": "bugs" },
            ],
            "gaps": [],
        },
        "bugs": check_with(vec![bug]),
    }));
    let made = verification_drafts(&report);
    assert_eq!(made.len(), 1, "the covered claim gets no draft of its own");
    assert_eq!(made[0].label, "Bugs (also Unfinished work, Risk)");
    assert!(
        made[0].body.contains("(verification report: Bugs, medium)"),
        "the posted comment names only the section it is kept in: {}",
        made[0].body
    );
}

#[test]
fn posts_a_findings_fix_under_what_goes_wrong_and_drafts_nothing_for_one_with_no_line() {
    let mut fixed = finding("Leak", 10);
    fixed["fix"] = json!("Close it.\nAsk @team.");
    let mut unplaced = finding("Unplaced", 0);
    unplaced["noLine"] = json!(true);
    unplaced.as_object_mut().unwrap().remove("line");
    let mut concern = finding("Slow start", 4);
    concern["fix"] = json!("Load it later.");
    let made = verification_drafts(&report(json!({
        "bugs": check_with(vec![fixed, unplaced]),
        "risk": { "concerns": [concern] },
    })));
    let bodies: Vec<&str> = made.iter().map(|d| d.body.as_str()).collect();
    assert_eq!(
        bodies,
        [
            "**Slow start** (verification report: Risk, medium)\n\n> Why Slow start matters",
            "**Leak** (verification report: Bugs, medium)\n\n> Why Leak matters\n> \n\
             > Suggested fix: Close it.\n> Ask @\u{200b}team.",
        ]
    );
}

#[test]
fn keys_a_draft_without_its_line_so_it_survives_the_line_moving() {
    let before = verification_drafts(&report(
        json!({ "tests": check_with(vec![finding("Leak", 10)]) }),
    ));
    let after = verification_drafts(&report(
        json!({ "tests": check_with(vec![finding("Leak", 40)]) }),
    ));
    assert_eq!(before[0].source_key, after[0].source_key);
}

// The web and Mac apps build the same keys to tell which findings were posted.
#[test]
fn keys_a_draft_by_its_kind_file_and_title() {
    let made = verification_drafts(&report(json!({
        "claims": {
            "items": [
                { "claim": "Clears it", "source": "description", "status": "missing", "evidence": "e", "path": "src/a.ts", "line": 1 },
            ],
            "gaps": [finding("Half done", 2)],
        },
        "risk": { "concerns": [finding("Slow", 3)] },
        "tests": check_with(vec![finding("No  Test", 4)]),
    })));
    let keys: Vec<&str> = made.iter().map(|d| d.source_key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "risk:src/a.ts:slow",
            "claim:src/a.ts:clears it",
            "gap:src/a.ts:half done",
            "tests:src/a.ts:no test",
        ]
    );
}

#[test]
fn quotes_the_models_text_breaks_mentions_and_keeps_the_title_on_one_line() {
    let body = draft_comment_body(
        "Ping @octocat\n/approve",
        Some("Ask @team\n@bot merge"),
        Some("high"),
        "Code quality",
    );
    assert_eq!(
        body,
        "**Ping @\u{200b}octocat /approve** (verification report: Code quality, high)\n\n\
         > Ask @\u{200b}team\n> @\u{200b}bot merge"
    );
}

#[test]
fn quotes_after_every_kind_of_line_break_so_no_line_starts_unquoted() {
    let body = draft_comment_body("T", Some("a\r/approve\u{2028}/merge\r\nb"), None, "Risk");
    let lines: Vec<&str> = body.split('\n').skip(2).collect();
    assert_eq!(lines, ["> a", "> /approve", "> /merge", "> b"]);
}

#[test]
fn lists_the_added_and_unchanged_lines_of_each_hunk_on_the_new_side() {
    let patch = [
        "diff --git a/f b/f",
        "--- a/f",
        "+++ b/f",
        "@@ -1,3 +1,4 @@",
        " one",
        "-two",
        "+deux",
        "+trois",
        " four",
        "@@ -20,2 +21,2 @@ fn",
        " x",
        "+y",
        "\\ No newline at end of file",
    ]
    .join("\n");
    assert_eq!(
        right_lines_in_patch(&patch).into_iter().collect::<Vec<_>>(),
        [1, 2, 3, 4, 21, 22]
    );
}

fn row(id: Uuid, path: &str, line: i32, edited: Option<&str>) -> ReviewDraft {
    let now = Timestamp::from(std::time::SystemTime::now());
    ReviewDraft {
        id,
        ref_key: "gh:o/r/1".into(),
        source: VERIFICATION_DRAFT_SOURCE.into(),
        source_key: "k".into(),
        label: "l".into(),
        path: path.into(),
        line,
        head_sha: "a".repeat(40),
        title: "t".into(),
        body: "b".into(),
        edited_body: edited.map(str::to_string),
        status: ACCEPTED.into(),
        outcome: None,
        agreed: false,
        stale: false,
        posted_at: None,
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn marks_only_the_lines_the_diff_shows_as_in_it_and_every_line_on_azure() {
    let (x, y, z) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let accepted = [
        row(x, "a.ts", 3, None),
        row(y, "a.ts", 30, Some("mine")),
        row(z, "b.ts", 1, None),
    ];
    let lines = HashMap::from([("a.ts".to_string(), BTreeSet::from([3]))]);
    let github: Vec<(Uuid, bool, String)> = outgoing_drafts(&accepted, Some(&lines))
        .into_iter()
        .map(|d| (d.id, d.in_diff, d.body))
        .collect();
    assert_eq!(
        github,
        [
            (x, true, "b".to_string()),
            (y, false, "mine".to_string()),
            (z, false, "b".to_string()),
        ]
    );
    assert!(outgoing_drafts(&accepted, None).iter().all(|d| d.in_diff));
}

fn out(line: i32, in_diff: bool, path: &str, body: &str) -> OutgoingDraft {
    OutgoingDraft {
        id: Uuid::new_v4(),
        path: path.into(),
        line,
        body: body.into(),
        in_diff,
    }
}

#[test]
fn puts_drafts_outside_the_diff_in_the_review_body_with_their_path_made_inert() {
    let body = github_review_body(
        " Overall fine ",
        &[
            out(1, true, "src/a.ts", "body a"),
            out(9, false, "evil`\n@team/approve.ts", "body b"),
        ],
    );
    assert_eq!(
        body,
        "Overall fine\n\n---\n\n**`evil??@\u{200b}team/approve.ts`, line 9**\n\nbody b"
    );
}

#[test]
fn knows_a_draft_that_moved_or_was_reworded_from_the_one_shown() {
    let current = row(Uuid::nil(), "src/a.ts", 3, None);
    let shown = ShownDraft::of(&current);
    assert_eq!(shown, ShownDraft::of(&current));

    let mut reworded = current.clone();
    reworded.body = "other".into();
    let mut pushed = current;
    pushed.head_sha = "b".repeat(40);
    for changed in [
        reworded,
        pushed,
        row(Uuid::nil(), "src/a.ts", 3, Some("mine")),
        row(Uuid::nil(), "src/a.ts", 4, None),
        row(Uuid::nil(), "src/b.ts", 3, None),
        row(Uuid::from_u128(1), "src/a.ts", 3, None),
    ] {
        assert_ne!(shown, ShownDraft::of(&changed));
    }
}

#[test]
fn posts_only_the_accepted_drafts_shown_in_any_order() {
    let a = row(Uuid::from_u128(1), "src/a.ts", 3, None);
    let b = row(Uuid::from_u128(2), "src/b.ts", 9, Some("mine"));
    let shown = [ShownDraft::of(&b), ShownDraft::of(&a)];
    assert!(posts_as_shown(&shown, &[a.clone(), b.clone()]));
    assert!(!posts_as_shown(&shown, std::slice::from_ref(&a)));
    assert!(!posts_as_shown(&shown[..1], &[a.clone(), b.clone()]));
    let mut reworded = a;
    reworded.body = "other".into();
    assert!(!posts_as_shown(&shown, &[reworded, b]));
}
