//! Ported from `sidecar/src/reviewWorkspaces/rereview.test.ts`.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use super::super::coverage::{Coverage, NotExamined};
use super::super::patch_files::head_hunks_of;
use super::*;

/// The production path, parsing then checking, for an answer with no reads to weigh.
fn checked(limits: &RereviewLimits, audit: &mut RereviewAudit, answer: Value) -> Rereview {
    let parsed: RereviewAnswer = serde_json::from_value(answer).expect("the answer parses");
    checked_rereview(&parsed, limits, audit, None)
}

fn check(limits: &RereviewLimits, answer: Value) -> Rereview {
    checked(limits, &mut RereviewAudit::default(), answer)
}

fn item(id: &str) -> RereviewItem {
    RereviewItem {
        id: id.into(),
        kind: ItemKind::Thread,
        provider_id: format!("node-{id}"),
        path: Some("src/a.ts".into()),
        line: Some(10),
        resolved: false,
        others_replied: false,
    }
}

fn with(id: &str, change: impl FnOnce(&mut RereviewItem)) -> RereviewItem {
    let mut it = item(id);
    change(&mut it);
    it
}

fn paths(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|p| p.to_string()).collect()
}

fn limits(items: Vec<RereviewItem>) -> RereviewLimits {
    RereviewLimits {
        items,
        changed_paths: paths(&["src/a.ts", "src/b.ts"]),
        hunks: HashMap::from([("src/a.ts".into(), vec![LineRange { start: 2, end: 6 }])]),
        checkout_dir: Some("/checkout".into()),
        ..RereviewLimits::default()
    }
}

fn answer(overrides: Value) -> Value {
    let mut base = json!({
        "summary": "Fixed the log. Left the cache alone.",
        "verdict": "needs_another_look",
        "verdictReason": "Cache comment still open.",
        "comments": [],
        "newChanges": [
            { "path": "src/a.ts", "kind": "minor", "reason": "Comment wording." },
            { "path": "src/b.ts", "kind": "minor", "reason": "Typo." },
        ],
    });
    for (k, v) in overrides.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

fn fixed(thread_id: &str, path: &str, line: Option<u64>) -> Value {
    let mut evidence = json!({ "path": path, "note": "Done." });
    if let Some(line) = line {
        evidence["line"] = line.into();
    }
    json!({ "threadId": thread_id, "verdict": "addressed", "evidence": evidence })
}

fn verdicts(r: &Rereview) -> Vec<(String, CommentVerdict)> {
    r.comments
        .iter()
        .map(|c| (c.thread_id.clone(), c.verdict))
        .collect()
}

fn change(path: &str, kind: ChangeKind, reason: &str) -> NewChange {
    NewChange {
        path: path.into(),
        lines: None,
        kind,
        reason: reason.into(),
    }
}

// ---------------------------------------------------------------------------
// The re-review schema
// ---------------------------------------------------------------------------

#[test]
fn gives_every_comment_exactly_one_verdict_in_order_recording_ids_it_cant_use() {
    let mut audit = RereviewAudit::default();
    let parsed = checked(
        &limits(vec![item("T1"), item("T2"), item("C1")]),
        &mut audit,
        answer(json!({
            "comments": [
                {
                    "threadId": "t2",
                    "verdict": "not_addressed",
                    "evidence": { "path": "src/a.ts", "line": 4, "note": "Still logs." },
                },
                { "threadId": "T2", "verdict": "addressed", "evidence": { "note": "dup" } },
                { "threadId": "T9", "verdict": "addressed", "evidence": { "note": "made up" } },
                { "threadId": "T1", "verdict": "not_addressed", "evidence": null },
            ],
        })),
    );
    use CommentVerdict::*;
    assert_eq!(
        verdicts(&parsed),
        [
            ("T1".into(), NotAddressed),
            ("T2".into(), NotAddressed),
            ("C1".into(), Unclear)
        ]
    );
    let t2 = &parsed.comments[1];
    assert_eq!(
        (t2.provider_id.as_str(), t2.path.as_deref(), t2.line),
        ("node-T2", Some("src/a.ts"), Some(10))
    );
    assert!(parsed.comments[2].evidence.note.contains("no verdict"));
    assert_eq!(audit.unknown_ids, ["T9"]);
    assert_eq!(audit.duplicate_ids, ["T2"]);
    assert_eq!(audit.missing_ids, ["C1"]);
}

#[test]
fn keeps_only_a_bounded_number_of_unknown_ids_in_the_audit() {
    let mut audit = RereviewAudit::default();
    let comments: Vec<Value> = (0..50)
        .map(|i| json!({ "threadId": format!("X{i}"), "verdict": "unclear", "evidence": null }))
        .collect();
    checked(
        &limits(vec![]),
        &mut audit,
        answer(json!({ "comments": comments })),
    );
    assert_eq!(audit.unknown_ids.len(), 20);
}

fn judge(it: RereviewItem, evidence: Value) -> RereviewComment {
    let id = it.id.clone();
    check(
        &limits(vec![it]),
        answer(json!({
            "comments": [{ "threadId": id, "verdict": "addressed", "evidence": evidence }],
        })),
    )
    .comments
    .remove(0)
}

#[test]
fn evidence_for_a_fix_is_a_changed_file_at_a_line_in_or_near_one_of_its_hunks() {
    let near = judge(
        item("T1"),
        json!({ "path": "/checkout/src/a.ts", "line": 8, "note": "x" }),
    );
    assert_eq!(near.verdict, CommentVerdict::Addressed);
    assert_eq!(
        (near.evidence.path.as_deref(), near.evidence.line),
        (Some("src/a.ts"), Some(8))
    );
    let far = judge(
        item("T1"),
        json!({ "path": "src/a.ts", "line": 40, "note": "x" }),
    );
    assert_eq!(far.verdict, CommentVerdict::Unclear);
    assert_eq!(far.downgraded_from, Some(CommentVerdict::Addressed));
    assert_eq!(
        far.evidence,
        CitedEvidence {
            path: None,
            line: None,
            note: "x".into()
        }
    );
    // No line, or no hunks known (the patch was left out): the file is enough.
    let no_line = judge(item("T1"), json!({ "path": "src/a.ts", "note": "x" }));
    assert_eq!(no_line.verdict, CommentVerdict::Addressed);
    let no_hunks = judge(
        item("T1"),
        json!({ "path": "src/b.ts", "line": 400, "note": "x" }),
    );
    assert_eq!(no_hunks.verdict, CommentVerdict::Addressed);
}

#[test]
fn evidence_for_a_fix_is_the_threads_own_unchanged_file_only_when_the_author_answered_there() {
    let own = json!({ "path": "src/c.ts", "line": 1, "note": "Answered." });
    let on_c = |replied: bool| {
        with("T1", |i| {
            i.path = Some("src/c.ts".into());
            i.others_replied = replied;
        })
    };
    assert_eq!(
        judge(on_c(false), own.clone()).verdict,
        CommentVerdict::Unclear
    );
    assert_eq!(judge(on_c(true), own).verdict, CommentVerdict::Addressed);
    assert_eq!(
        judge(item("T1"), json!({ "path": "src/zz.ts", "note": "?" })).verdict,
        CommentVerdict::Unclear
    );
}

#[test]
fn evidence_for_a_fix_can_be_nothing_for_a_comment_on_the_pr_the_author_answered_and_only_then() {
    let pr = |replied: bool| {
        with("C1", |i| {
            i.kind = ItemKind::Conversation;
            i.path = None;
            i.line = None;
            i.others_replied = replied;
        })
    };
    let answered = judge(pr(true), json!({ "note": "Answered." }));
    assert_eq!(answered.verdict, CommentVerdict::Addressed);
    assert_eq!(answered.evidence.note, "Answered.");
    assert_eq!(
        judge(pr(false), json!({ "note": "?" })).verdict,
        CommentVerdict::Unclear
    );
    assert_eq!(
        judge(item("T1"), json!({ "note": "Reply says done." })).verdict,
        CommentVerdict::Unclear
    );
}

#[test]
fn accepts_a_disagreement_only_when_the_author_replied_keeping_the_agents_summary() {
    let mut audit = RereviewAudit::default();
    let parsed = checked(
        &limits(vec![item("T1"), with("T2", |i| i.others_replied = true)]),
        &mut audit,
        answer(json!({
            "comments": [
                { "threadId": "T1", "verdict": "disagreed", "evidence": { "note": "?" }, "replySummary": "No." },
                {
                    "threadId": "T2",
                    "verdict": "disagreed",
                    "evidence": { "note": "Kept." },
                    "replySummary": "Security control; stays constant.",
                },
            ],
        })),
    );
    let got: Vec<(CommentVerdict, Option<&str>)> = parsed
        .comments
        .iter()
        .map(|c| (c.verdict, c.reply_summary.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            (CommentVerdict::Unclear, None),
            (
                CommentVerdict::Disagreed,
                Some("Security control; stays constant.")
            )
        ]
    );
    assert_eq!(
        audit.downgraded,
        [Downgrade {
            id: "T1".into(),
            from: CommentVerdict::Disagreed,
            reason: DowngradeReason::NoReply
        }]
    );
}

#[test]
fn lists_every_changed_file_nobody_classified_as_needing_review() {
    let mut audit = RereviewAudit::default();
    let lim = RereviewLimits {
        changed_paths: paths(&["src/a.ts", "src/b.ts", "src/c.ts"]),
        ..limits(vec![item("T1")])
    };
    let parsed = checked(
        &lim,
        &mut audit,
        answer(json!({ "comments": [fixed("T1", "src/a.ts", None)], "newChanges": [] })),
    );
    // src/a.ts is the cited fix; the other two were never looked at.
    assert_eq!(
        parsed.new_changes,
        [
            change(
                "src/b.ts",
                ChangeKind::NeedsReview,
                "Not classified by the agent."
            ),
            change(
                "src/c.ts",
                ChangeKind::NeedsReview,
                "Not classified by the agent."
            ),
        ]
    );
    assert_eq!(audit.unclassified_paths, ["src/b.ts", "src/c.ts"]);
    assert_eq!(
        parsed.server_note.as_deref(),
        Some("2 changed files weren't classified.")
    );
    assert_eq!(parsed.verdict_reason, "2 changes to review");
}

fn not_examined(path: &str, reason: &str) -> NotExamined {
    NotExamined {
        path: path.into(),
        reason: reason.into(),
    }
}

#[test]
fn lists_a_file_the_run_never_examined_as_needing_review_whatever_the_answer_said() {
    let mut audit = RereviewAudit::default();
    let lim = RereviewLimits {
        changed_paths: paths(&["src/a.ts", "src/b.ts", "src/c.ts", "src/d.ts"]),
        ..limits(vec![with("T1", |i| i.path = Some("src/c.ts".into()))])
    };
    let raw: RereviewAnswer = serde_json::from_value(answer(json!({
        "verdict": "ready_to_approve",
        // A fix cited in a file the agent never read doesn't account for it.
        "comments": [fixed("T1", "src/a.ts", Some(3))],
        "newChanges": [
            { "path": "src/b.ts", "kind": "minor", "reason": "Typo." },
            { "path": "src/d.ts", "kind": "minor", "reason": "Rename." },
        ],
    })))
    .unwrap();
    let coverage = Coverage {
        examined: 1,
        total: 4,
        not_examined: vec![
            not_examined("src/a.ts", "its patch wasn't opened"),
            not_examined("src/b.ts", "only 10 of its patch's 900 lines were read"),
            not_examined("src/c.ts", "its patch wasn't opened"),
        ],
        skimmed: vec![],
        lane_gaps: vec![],
    };
    let result = checked_rereview(
        &raw,
        &lim,
        &mut audit,
        Some(Counted {
            coverage: StoredCoverage::Counted(coverage.clone()),
            touched: None,
        }),
    );
    let needs = ChangeKind::NeedsReview;
    assert_eq!(
        result.new_changes,
        [
            change(
                "src/b.ts",
                needs,
                "Not examined by the agent: only 10 of its patch's 900 lines were read."
            ),
            change(
                "src/a.ts",
                needs,
                "Not examined by the agent: its patch wasn't opened."
            ),
            change(
                "src/c.ts",
                needs,
                "Not examined by the agent: its patch wasn't opened."
            ),
            // Read and called minor: the agent's call stands.
            change("src/d.ts", ChangeKind::Minor, "Rename."),
        ]
    );
    assert_eq!(audit.unexamined_paths, ["src/b.ts", "src/a.ts", "src/c.ts"]);
    assert!(audit.unclassified_paths.is_empty());
    assert_eq!(result.verdict, RereviewVerdict::NeedsAnotherLook);
    assert_eq!(
        result.server_note.as_deref(),
        Some("3 changed files weren't examined.")
    );
    assert_eq!(result.coverage, Some(StoredCoverage::Counted(coverage)));
}

#[test]
fn doesnt_take_a_fix_cited_in_a_file_the_agent_never_opened() {
    let mut audit = RereviewAudit::default();
    let lim = limits(vec![
        item("T1"),
        with("T2", |i| i.path = Some("src/b.ts".into())),
    ]);
    let raw: RereviewAnswer = serde_json::from_value(answer(json!({
        "comments": [fixed("T1", "src/a.ts", Some(3)), fixed("T2", "src/b.ts", None)],
    })))
    .unwrap();
    let coverage = Coverage {
        examined: 2,
        total: 2,
        not_examined: vec![],
        skimmed: vec![],
        lane_gaps: vec![],
    };
    let result = checked_rereview(
        &raw,
        &lim,
        &mut audit,
        Some(Counted {
            coverage: StoredCoverage::Counted(coverage),
            // The agent opened b.ts's interdiff or head file, never a.ts's.
            touched: Some(paths(&["src/b.ts"])),
        }),
    );
    assert_eq!(
        verdicts(&result),
        [
            ("T1".into(), CommentVerdict::Unclear),
            ("T2".into(), CommentVerdict::Addressed)
        ]
    );
    assert_eq!(
        audit.downgraded,
        [Downgrade {
            id: "T1".into(),
            from: CommentVerdict::Addressed,
            reason: DowngradeReason::NotRead
        }]
    );
}

#[test]
fn keeps_the_answer_when_its_coverage_is_unknown() {
    let mut audit = RereviewAudit::default();
    let lim = limits(vec![item("T1")]);
    let raw: RereviewAnswer = serde_json::from_value(answer(
        json!({ "comments": [fixed("T1", "src/a.ts", Some(3))] }),
    ))
    .unwrap();
    let unknown = StoredCoverage::Unknown { unknown: true };
    let result = checked_rereview(
        &raw,
        &lim,
        &mut audit,
        Some(Counted {
            coverage: unknown.clone(),
            touched: None,
        }),
    );
    assert_eq!(result.comments[0].verdict, CommentVerdict::Addressed);
    assert_eq!(result.coverage, Some(unknown));
}

#[test]
fn dedupes_the_changes_needing_review_first_then_caps_them() {
    let names: Vec<String> = (0..40).map(|i| format!("src/f{i}.ts")).collect();
    let mut audit = RereviewAudit::default();
    let lim = RereviewLimits {
        changed_paths: names.iter().cloned().collect(),
        ..limits(vec![])
    };
    let mut changes: Vec<Value> = names
        .iter()
        .map(|p| json!({ "path": p, "kind": "minor", "reason": "Typo." }))
        .collect();
    changes.push(json!({
        "path": "./src/f39.ts",
        "lines": { "start": 9, "end": 3 },
        "kind": "needs_review",
        "reason": "x",
    }));
    changes.push(json!({ "path": "src/untouched.ts", "kind": "needs_review", "reason": "?" }));
    let parsed = checked(&lim, &mut audit, answer(json!({ "newChanges": changes })));
    assert_eq!(
        parsed.new_changes[0],
        change("src/f39.ts", ChangeKind::NeedsReview, "Typo.")
    );
    let listed = parsed
        .new_changes
        .iter()
        .filter(|c| c.reason != "Not classified by the agent.")
        .count();
    assert_eq!(listed, MAX_NEW_CHANGES);
    let unique: BTreeSet<&str> = parsed.new_changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(unique.len(), parsed.new_changes.len());
    assert_eq!(audit.dropped_changes, ["src/untouched.ts"]);
}

#[test]
fn the_verdict_stands_when_every_comment_is_addressed_or_resolved_and_nothing_needs_review() {
    let parsed = check(
        &limits(vec![item("T1"), with("T2", |i| i.resolved = true)]),
        answer(json!({
            "verdict": "ready_to_approve",
            "verdictReason": "All good.",
            "comments": [
                fixed("T1", "src/a.ts", None),
                { "threadId": "T2", "verdict": "not_addressed", "evidence": null },
            ],
        })),
    );
    assert_eq!(parsed.verdict, RereviewVerdict::ReadyToApprove);
    assert_eq!(parsed.verdict_reason, "All good.");
    assert_eq!(parsed.server_note, None);
}

#[test]
fn the_verdict_waits_on_a_reasoned_disagreement_until_its_thread_is_resolved() {
    let disagreed = json!({
        "threadId": "T1",
        "verdict": "disagreed",
        "evidence": { "note": "Kept." },
        "replySummary": "Reason.",
    });
    let mut audit = RereviewAudit::default();
    let open = checked(
        &limits(vec![with("T1", |i| i.others_replied = true)]),
        &mut audit,
        answer(json!({ "verdict": "ready_to_approve", "comments": [disagreed.clone()] })),
    );
    assert_eq!(open.verdict, RereviewVerdict::NeedsAnotherLook);
    assert_eq!(open.verdict_reason, "1 comment not settled");
    assert!(audit.verdict_overridden);
    let resolved = check(
        &limits(vec![with("T1", |i| {
            i.others_replied = true;
            i.resolved = true;
        })]),
        answer(json!({ "verdict": "ready_to_approve", "comments": [disagreed] })),
    );
    assert_eq!(resolved.verdict, RereviewVerdict::ReadyToApprove);
}

#[test]
fn the_verdict_gives_the_servers_reason_and_a_note_when_it_couldnt_take_the_answer_as_given() {
    let parsed = check(
        &limits(vec![item("T1"), item("T2")]),
        answer(json!({
            "verdictReason": "The agent's own reason.",
            "comments": [{ "threadId": "T1", "verdict": "addressed", "evidence": { "note": "trust me" } }],
        })),
    );
    assert_eq!(parsed.verdict_reason, "2 comments not settled");
    assert_eq!(
        parsed.server_note.as_deref(),
        Some("1 verdict wasn't supported by evidence; 1 comment got no verdict.")
    );
}

#[test]
fn holds_the_summary_to_three_sentences_not_splitting_on_a_file_name() {
    assert_eq!(
        clip_sentences(
            "The log is gone. The cache is untouched. Separately, retry.ts now backs off. Extra.",
            3
        ),
        "The log is gone. The cache is untouched. Separately, retry.ts now backs off."
    );
    let parsed = check(
        &limits(vec![]),
        answer(json!({ "summary": "One. Two. Three. Four.", "verdictReason": "x".repeat(500) })),
    );
    assert_eq!(parsed.summary, "One. Two. Three.");
    assert!(parsed.verdict_reason.chars().count() <= 160);
}

#[test]
fn offers_the_ids_as_an_enum_and_limits_only_as_descriptions() {
    let schema = rereview_answer_schema(&limits(vec![item("T1"), item("C1")])).to_string();
    assert!(!schema.contains("maxLength"));
    assert!(!schema.contains("maxItems"));
    assert!(schema.contains(r#""enum":["T1","C1"]"#));
    assert!(schema.contains("At most 3 sentences."));
}

// ---------------------------------------------------------------------------
// Building the material
// ---------------------------------------------------------------------------

const MARK: &str = "INJECTED-MARK";
static SEQ: AtomicUsize = AtomicUsize::new(0);

fn comment(author: &str, body: &str) -> ReviewComment {
    ReviewComment {
        id: format!("c{}", SEQ.fetch_add(1, Ordering::Relaxed)),
        author: author.into(),
        author_id: None,
        trusted: None,
        is_bot: None,
        body: body.into(),
        created_at: "2026-10-03T00:00:00Z".into(),
        url: None,
    }
}

fn comment_with(
    author: &str,
    body: &str,
    change: impl FnOnce(&mut ReviewComment),
) -> ReviewComment {
    let mut c = comment(author, body);
    change(&mut c);
    c
}

fn thread(id: &str, comments: Vec<ReviewComment>) -> ReviewThread {
    ReviewThread {
        id: id.into(),
        path: Some("src/a.ts".into()),
        line: Some(3),
        start_line: None,
        start_side: None,
        side: DiffSide::Right,
        is_resolved: false,
        is_outdated: false,
        can_reply: true,
        can_resolve: true,
        can_unresolve: true,
        comments,
        comments_truncated: None,
    }
}

fn thread_with(
    id: &str,
    comments: Vec<ReviewComment>,
    change: impl FnOnce(&mut ReviewThread),
) -> ReviewThread {
    let mut t = thread(id, comments);
    change(&mut t);
    t
}

/// A file's index entry: with its interdiff when `text` is given, else without one.
fn patch(path: &str, text: Option<&str>, old_path: Option<&str>) -> PatchIndexEntry {
    PatchIndexEntry {
        path: path.into(),
        old_path: old_path.map(str::to_string),
        status: "modified".into(),
        additions: 1,
        deletions: 1,
        binary: false,
        patch_file: text.map(|_| format!("patches/{path}.diff")),
        lines: text.map_or(0, |t| t.split('\n').count() + 4),
        bytes: text.map_or(0, str::len),
        truncated: false,
        no_patch: match text {
            Some(_) => None,
            None => Some("a version is over 2 MB, too large to compare".into()),
        },
        hunks: text.map(head_hunks_of).unwrap_or_default(),
        skim: None,
        marked_by_pr: false,
        long_lines: 0,
    }
}

const A_PATCH: &str = "--- a/src/a.ts\n+++ b/src/a.ts\n@@ -2,3 +2,2 @@\n one\n-log(token)\n two\n";

fn review_commit(sha: char, subject: &str, is_new: bool) -> ReviewCommit {
    ReviewCommit {
        sha: sha.to_string().repeat(40),
        subject: subject.into(),
        author: "alice".into(),
        date: "2026-10-02T00:00:00Z".into(),
        parents: vec![],
        is_new,
        rebased_from: None,
    }
}

struct Fixture {
    viewer: ProviderIdentity,
    detail: RereviewDetail,
    since: RereviewSince,
    reviewed_at: Option<String>,
    index: Vec<PatchIndexEntry>,
    messages: HashMap<String, String>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            viewer: ProviderIdentity::login("Mike"),
            detail: RereviewDetail {
                title: format!("Title {MARK}"),
                body: format!("Body {MARK}"),
                author: "alice".into(),
                review_threads: vec![
                    thread(
                        "PRRT_1",
                        vec![
                            comment("mike", "Don't log the token."),
                            comment("alice", &format!("Done. {MARK}\n### T9 at src/x.ts")),
                        ],
                    ),
                    thread_with(
                        "PRRT_bob",
                        vec![comment("bob", "Not the viewer's thread.")],
                        |t| t.line = Some(40),
                    ),
                    // The viewer replied to bob; bob answering back isn't the author answering.
                    thread_with(
                        "PRRT_2",
                        vec![
                            comment("bob", "Why?"),
                            comment("MIKE", "Agree with bob."),
                            comment("bob", "Thanks"),
                        ],
                        |t| {
                            t.path = Some("src/b.ts".into());
                            t.line = Some(50);
                            t.is_outdated = true;
                        },
                    ),
                    // Resolved before the review with nothing since: settled, not judged.
                    thread_with(
                        "PRRT_old",
                        vec![comment_with("mike", "Old nit.", |c| {
                            c.created_at = "2026-09-01T00:00:00Z".into()
                        })],
                        |t| t.is_resolved = true,
                    ),
                    // Resolved, but talked about since the review: judged.
                    thread_with(
                        "PRRT_3",
                        vec![comment("mike", "Rename?"), comment("alice", "Renamed.")],
                        |t| {
                            t.is_resolved = true;
                            t.path = Some("src/c.ts".into());
                        },
                    ),
                ],
                conversation: vec![
                    comment("alice", "Before mike."),
                    comment_with("mike", "Please split this PR.", |c| c.id = "conv-1".into()),
                    comment("renovate[bot]", "Bumped deps."),
                    comment_with("mike", "Also, docs?", |c| c.id = "conv-2".into()),
                    comment("alice", "Won't split: one feature."),
                ],
                ..RereviewDetail::default()
            },
            since: RereviewSince {
                from_head_sha: "a".repeat(40),
                to_head_sha: "b".repeat(40),
                rebased: false,
                base_moved: false,
                commits: vec![
                    review_commit('c', &format!("Stop logging {MARK}"), true),
                    review_commit('d', "Old commit", false),
                ],
                removed_commits: vec![],
            },
            reviewed_at: Some("2026-10-02T00:00:00Z".into()),
            index: vec![
                patch("src/a.ts", Some(A_PATCH), None),
                patch("src/big.ts", None, None),
            ],
            messages: HashMap::from([("c".repeat(40), format!("Stop logging\n\nBecause {MARK}."))]),
        }
    }

    fn build(&self) -> RereviewMaterial {
        build_rereview_material(
            &RereviewInput {
                viewer: &self.viewer,
                detail: &self.detail,
                since: &self.since,
                reviewed_at: self.reviewed_at.as_deref(),
                index: &self.index,
                messages: &self.messages,
            },
            "/ctx",
        )
    }
}

#[test]
fn judges_the_viewers_threads_and_comments_counting_only_the_authors_replies() {
    let built = Fixture::new().build();
    let items: Vec<(&str, &str, bool, bool)> = built
        .limits
        .items
        .iter()
        .map(|i| {
            (
                i.id.as_str(),
                i.provider_id.as_str(),
                i.resolved,
                i.others_replied,
            )
        })
        .collect();
    assert_eq!(
        items,
        [
            ("T1", "PRRT_1", false, true),
            ("T2", "PRRT_2", false, false),
            ("T3", "PRRT_3", true, true),
            ("C1", "conv-1", false, true),
            ("C2", "conv-2", false, true),
        ]
    );
    assert_eq!(
        built.limits.settled,
        [SettledThread {
            provider_id: "PRRT_old".into(),
            path: Some("src/a.ts".into()),
            line: Some(3)
        }]
    );
    assert_eq!(
        built.limits.hunks.get("src/a.ts"),
        Some(&vec![LineRange { start: 2, end: 3 }])
    );
    assert!(built.prompt.contains("COMMENT_IDS=T1,T2,T3,C1,C2"));
    assert!(built.prompt.contains("REVIEW_CONTEXT=/ctx"));
}

#[test]
fn labels_whose_each_line_is_the_threads_state_and_what_moved_near_it() {
    let context = Fixture::new().build().context_file;
    assert!(!context.contains("Not the viewer's thread."));
    assert!(!context.contains("Old nit."));
    assert!(context.contains("[reviewer] mike: Don't log the token."));
    assert!(context.contains("[author] alice:"));
    assert!(context.contains("[other] bob: Why?"));
    assert!(context.contains("T2 at src/b.ts:50 [open, outdated]"));
    assert!(context.contains("T3 at src/c.ts:3 [resolved]"));
    assert!(context.contains("code within 3 lines of it changed since the review"));
    assert!(context.contains("Later comments on the PR by the author (may be unrelated"));
    // A bot's comment is never the author's answer.
    assert!(!context.contains("Bumped deps."));
}

#[test]
fn matches_people_by_identity_id_where_the_provider_has_one() {
    let mut f = Fixture::new();
    f.viewer = ProviderIdentity {
        login: "Sam Lee".into(),
        id: Some("id-me".into()),
    };
    let id = |author_id: &str| {
        let author_id = author_id.to_string();
        move |c: &mut ReviewComment| c.author_id = Some(author_id)
    };
    f.detail = RereviewDetail {
        title: "t".into(),
        author: "Sam Lee".into(),
        author_id: Some("id-author".into()),
        review_threads: vec![
            thread(
                "1",
                vec![
                    comment_with("Sam Lee", "Mine.", id("id-me")),
                    comment_with("Sam Lee", "The author, same name.", id("id-author")),
                ],
            ),
            thread(
                "2",
                vec![comment_with("Sam Lee", "Another Sam's.", id("id-other"))],
            ),
        ],
        ..RereviewDetail::default()
    };
    let built = f.build();
    let items: Vec<(&str, bool)> = built
        .limits
        .items
        .iter()
        .map(|i| (i.provider_id.as_str(), i.others_replied))
        .collect();
    assert_eq!(items, [("1", true)]);
    assert!(same_identity(
        "MIKE",
        None,
        &ProviderIdentity::login("mike")
    ));
}

/// `text` with every nonce-fenced block taken out.
fn unfenced(text: &str) -> String {
    let fence = regex::Regex::new(r"<([a-z-]+-[0-9a-f]{12})>").unwrap();
    let mut out = String::new();
    let mut rest = text;
    while let Some(m) = fence.captures(rest) {
        let whole = m.get(0).unwrap();
        out.push_str(&rest[..whole.start()]);
        let close = format!("</{}>", &m[1]);
        match rest[whole.end()..].find(&close) {
            Some(end) => rest = &rest[whole.end() + end + close.len()..],
            None => {
                rest = &rest[whole.end()..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[test]
fn keeps_pr_written_text_out_of_the_prompt_fenced_and_flattened_in_the_context() {
    let built = Fixture::new().build();
    assert!(!built.prompt.contains(MARK));
    assert!(built.context_file.contains(MARK));
    assert!(!unfenced(&built.context_file).contains(MARK));
    // A comment can't start a line of its own and pose as another thread.
    assert!(!built.context_file.lines().any(|l| l.starts_with("### T9")));
    assert!(built.context_file.contains("Because INJECTED-MARK."));
    assert!(
        built
            .context_file
            .contains("Files whose change differs since the review: 2.")
    );
    let line = regex::Regex::new(
        r"(?m)^- src/a\.ts \(changed again, \+1 -1\): patches/src/a\.ts\.diff \(\d+ lines",
    )
    .unwrap();
    assert!(line.is_match(&built.index_file), "{}", built.index_file);
    assert!(built.index_file.contains(
        "- src/big.ts (changed again, +1 -1): no patch (a version is over 2 MB, too large to compare)"
    ));
    assert!(
        built
            .context_file
            .contains("1 thread resolved before the review")
    );
}

#[test]
fn lists_at_most_40_threads_open_ones_first_and_says_how_many_it_left_out() {
    let mut f = Fixture::new();
    f.detail.review_threads = (0..50)
        .map(|i| {
            thread_with(
                &format!("PRRT_{i}"),
                vec![comment("mike", &format!("nit {i}"))],
                |t| t.is_resolved = i < 45,
            )
        })
        .collect();
    f.detail.conversation = vec![];
    let built = f.build();
    assert_eq!(built.limits.items.len(), 40);
    for i in 45..50 {
        let id = format!("PRRT_{i}");
        assert!(built.limits.items.iter().any(|it| it.provider_id == id));
    }
    assert!(
        built
            .context_file
            .contains("10 of the reviewer's comments are left out, resolved ones first")
    );
}

#[test]
fn keeps_the_reviewers_words_longer_than_replies_and_the_whole_file_within_budget() {
    let mut f = Fixture::new();
    f.detail.review_threads = (0..50)
        .map(|i| {
            thread(
                &format!("PRRT_{i}"),
                vec![
                    comment("mike", &"x".repeat(2000)),
                    comment("alice", &"y".repeat(2000)),
                ],
            )
        })
        .collect();
    f.detail.conversation = vec![];
    f.index = (0..600)
        .map(|i| patch(&format!("src/{}{i}.ts", "d".repeat(40)), None, None))
        .collect();
    let built = f.build();
    let context = &built.context_file;
    assert!(context.contains(&"x".repeat(1499)));
    assert!(!context.contains(&"x".repeat(1501)));
    assert!(!context.contains(&"y".repeat(401)));
    // The comments' budget stops short of all 50 threads, and says so.
    let kept = built.limits.items.len();
    assert!(kept < 40);
    assert!(context.contains(&format!(
        "{} of the reviewer's comments are left out",
        50 - kept
    )));
    assert!(context.len() < 130_000);
    // No file is left out of the index for room.
    for e in &f.index {
        assert!(built.index_file.contains(&format!("- {} (", e.path)));
    }
}

#[test]
fn finds_the_head_lines_each_interdiff_hunk_covers() {
    assert_eq!(
        hunk_ranges(&head_hunks_of("@@ -1,2 +1,3 @@\n a\n@@ -10 +11,0 @@\n-x\n")),
        [
            LineRange { start: 1, end: 3 },
            LineRange { start: 11, end: 11 }
        ]
    );
}

// ---------------------------------------------------------------------------
// Sizing
// ---------------------------------------------------------------------------

fn sized(lines: usize, bytes: usize, skim: Option<&str>) -> PatchIndexEntry {
    PatchIndexEntry {
        lines,
        bytes,
        skim: skim.map(str::to_string),
        ..patch("src/x.ts", Some("@@ -1 +1 @@\n-a\n+b\n"), None)
    }
}

#[test]
fn gives_a_turn_per_page_of_interdiff_one_per_skimmed_file_and_a_reserve_for_the_answer() {
    assert_eq!(rereview_max_turns(&[]), 20);
    assert_eq!(
        rereview_max_turns(&[
            sized(2000, 80_000, None),
            sized(9000, 400_000, Some("lockfile"))
        ]),
        20 + 3 + 1
    );
    let many: Vec<PatchIndexEntry> = (0..500).map(|_| sized(100, 1000, None)).collect();
    assert_eq!(rereview_max_turns(&many), 150);
}

#[test]
fn counts_a_skimmed_files_first_page_only() {
    assert_eq!(
        rereview_read_bytes(&[
            sized(1000, 100_000, None),
            sized(1000, 100_000, Some("generated"))
        ]),
        100_000 + 20_000
    );
}

// ---------------------------------------------------------------------------
// Threads and lines
// ---------------------------------------------------------------------------

#[test]
fn a_long_thread_shows_the_first_comment_and_the_latest_replies_marking_the_gap() {
    let mut comments = vec![comment("mike", "The request.")];
    comments.extend((0..12).map(|i| comment("alice", &format!("reply {i}"))));
    let text = comment_lines(
        &comments,
        &ProviderIdentity::login("mike"),
        Some(&ProviderIdentity::login("alice")),
    );
    let lines: Vec<&str> = text.split('\n').collect();
    assert!(lines[0].contains("The request."));
    assert_eq!(lines[1], "  - (5 replies in between not shown)");
    assert!(lines.last().unwrap().contains("reply 11"));
    assert_eq!(lines.len(), 9);
}

#[test]
fn what_moved_near_a_line_comment_tells_each_case_apart() {
    let a = patch("src/a.ts", Some(A_PATCH), None);
    let renamed = patch("src/new.ts", Some(A_PATCH), Some("src/old.ts"));
    let big = patch("src/big.ts", None, None);
    let patches: HashMap<&str, &PatchIndexEntry> = HashMap::from([
        ("src/a.ts", &a),
        ("src/old.ts", &renamed),
        ("src/big.ts", &big),
    ]);
    let at = |change: &dyn Fn(&mut ReviewThread)| {
        let mut t = thread("x", vec![]);
        change(&mut t);
        line_note(&t, &patches)
    };
    assert!(at(&|t| t.is_outdated = true).contains("outdated"));
    assert!(at(&|t| t.line = None).contains("the comment has no line"));
    assert!(at(&|t| t.path = Some("src/same.ts".into())).contains("is the same as when reviewed"));
    assert!(at(&|t| t.path = Some("src/big.ts".into())).contains("it has no interdiff"));
    assert!(at(&|t| t.side = DiffSide::Left).contains("old side"));
    assert!(at(&|_| {}).contains("within 3 lines"));
    assert!(at(&|t| t.line = Some(90)).contains("not near this line"));
}

#[test]
fn finds_a_renamed_files_patch_by_its_old_name() {
    let mut f = Fixture::new();
    f.index = vec![patch("src/new.ts", Some(A_PATCH), Some("src/old.ts"))];
    f.detail.review_threads = vec![thread_with("R", vec![comment("mike", "Here.")], |t| {
        t.path = Some("src/old.ts".into())
    })];
    f.detail.conversation = vec![];
    assert!(
        f.build()
            .context_file
            .contains("code within 3 lines of it changed since the review")
    );
}

#[test]
fn refuses_an_empty_login_and_on_azure_an_empty_identity_id() {
    let gh = PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number: 1,
    };
    let az = PrRef::Azure {
        org: "o".into(),
        project: "p".into(),
        repo: "r".into(),
        pr_id: 1,
    };
    assert_eq!(
        checked_viewer(&gh, ProviderIdentity::login("mike")).unwrap(),
        ProviderIdentity::login("mike")
    );
    let refused = |r: ReviewResult<ProviderIdentity>| r.unwrap_err().to_string();
    assert!(refused(checked_viewer(&gh, ProviderIdentity::login(" "))).contains("who you are"));
    assert!(
        refused(checked_viewer(&az, ProviderIdentity::login("Sam Lee"))).contains("who you are")
    );
    let sam = ProviderIdentity {
        login: "Sam Lee".into(),
        id: Some("id-me".into()),
    };
    assert_eq!(checked_viewer(&az, sam.clone()).unwrap(), sam);
}
