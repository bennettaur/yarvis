//! The report schema, removing duplicates, and putting a section's answers
//! together.

use serde_json::{Value, json};

use super::answer::{FLOW_ID_CHARS, MAX_FINDINGS, MAX_MUST_READ, MAX_MUST_READ_FLAGS};
use super::report::*;
use super::{REPORT_SECTIONS, ReportSection, default_sections, section_parts};
use crate::features::pr::graph::MAX_DIAGRAM_NODES;

fn limits_for(sections: Vec<ReportSection>) -> ReportLimits {
    ReportLimits {
        summary_words: 10,
        must_read_max: 2,
        changed_paths: ["src/a.ts", "src/b.ts", "src/c.ts"]
            .map(String::from)
            .into(),
        checkout_dir: None,
        sections,
    }
}

fn limits() -> ReportLimits {
    limits_for(default_sections())
}

fn pass() -> Value {
    json!({ "status": "pass", "findings": [] })
}

fn report_with(overrides: Value) -> Value {
    let mut report = json!({
        "summary": "Retries failed uploads.",
        "mustRead": [],
        "changeMap": {
            "intent": "Retry failed uploads.",
            "themes": [{
                "title": "Retry uploads",
                "description": "d",
                "risk": "low",
                "cohesion": "core",
                "question": "",
                "files": [{ "path": "src/a.ts" }],
            }],
        },
        "claims": { "items": [], "gaps": [] },
        "risk": { "level": "low", "clientImpact": "None: internal only.", "mitigations": [], "concerns": [] },
        "malice": pass(),
        "security": pass(),
        "rollout": pass(),
        "externalServices": pass(),
        "tests": pass(),
        "complexity": pass(),
        "performance": pass(),
        "comments": pass(),
        "observability": pass(),
        "bugs": pass(),
        "improvements": pass(),
        "quality": pass(),
        "approach": { "rating": "no-simpler", "reason": "Fits.", "alternative": "" },
    });
    for (k, v) in overrides.as_object().unwrap() {
        report[k] = v.clone();
    }
    report
}

fn base_risk() -> Value {
    report_with(json!({}))["risk"].clone()
}

fn risk_with(extra: Value) -> Value {
    let mut risk = base_risk();
    for (k, v) in extra.as_object().unwrap() {
        risk[k] = v.clone();
    }
    risk
}

fn finding(title: &str, extra: Value) -> Value {
    let mut f = json!({ "title": title, "detail": "d", "severity": "medium" });
    for (k, v) in extra.as_object().unwrap() {
        f[k] = v.clone();
    }
    f
}

fn parse_with(limits: &ReportLimits, answer: Value) -> (Report, ReportAudit) {
    let mut audit = ReportAudit::default();
    let report = parse_report(&answer, limits, &mut audit).expect("the answer parses");
    (report, audit)
}

fn parse(answer: Value) -> Report {
    parse_with(&limits(), answer).0
}

fn titles(report: &Report, section: &str) -> Vec<String> {
    report[section]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["title"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn cuts_the_summary_to_the_word_cap_at_a_sentence_end_when_one_keeps_most_of_it() {
    let parsed = parse(report_with(json!({
        "summary": "One two three four five six seven. Eight nine ten eleven twelve.",
    })));
    assert_eq!(parsed["summary"], "One two three four five six seven.");
}

#[test]
fn keeps_only_must_reads_that_are_changed_files_once_each_up_to_the_prs_cap() {
    let (parsed, audit) = parse_with(
        &limits(),
        report_with(json!({ "mustRead": [
            { "path": "src/a.ts", "purpose": "Retries uploads.", "reason": "core", "lines": { "start": 40, "end": 10 } },
            { "path": "../../etc/passwd", "reason": "not changed" },
            { "path": "src/a.ts", "reason": "again" },
            { "path": "src/b.ts", "reason": "second", "lines": null },
            { "path": "src/c.ts", "reason": "over the cap" },
        ]})),
    );
    assert_eq!(
        parsed["mustRead"],
        json!([
            { "path": "src/a.ts", "purpose": "Retries uploads.", "reason": "core", "why": "", "lines": { "start": 10, "end": 40 }, "flags": [] },
            { "path": "src/b.ts", "purpose": "", "reason": "second", "why": "", "flags": [] },
        ])
    );
    assert_eq!(audit.dropped_must_reads, vec!["../../etc/passwd"]);
}

#[test]
fn keeps_a_must_reads_flags_capped_with_any_invalid_line_dropped() {
    let parsed = parse(report_with(json!({ "mustRead": [{
        "path": "src/a.ts",
        "reason": "core",
        "flags": [
            { "note": "retries never decremented", "line": 17 },
            { "note": "no line", "line": -1 },
            { "note": "third" },
            { "note": "over the cap", "line": 4 },
        ],
    }]})));
    assert_eq!(
        parsed["mustRead"][0]["flags"],
        json!([
            { "note": "retries never decremented", "line": 17 },
            { "note": "no line" },
            { "note": "third" },
        ])
    );
}

#[test]
fn reads_null_flags_as_none() {
    let parsed = parse(report_with(
        json!({ "mustRead": [{ "path": "src/a.ts", "reason": "core", "flags": null }] }),
    ));
    assert_eq!(parsed["mustRead"][0]["flags"], json!([]));
}

#[test]
fn reads_an_invalid_line_range_as_no_range_or_as_its_one_valid_end() {
    let parsed = parse(report_with(json!({ "mustRead": [
        { "path": "src/a.ts", "reason": "r", "lines": { "start": -3, "end": 12 } },
        { "path": "src/b.ts", "reason": "r", "lines": { "start": 0, "end": 1.5 } },
    ]})));
    assert_eq!(
        parsed["mustRead"][0]["lines"],
        json!({ "start": 12, "end": 12 })
    );
    assert!(parsed["mustRead"][1].get("lines").is_none());
}

#[test]
fn derives_a_checks_status_from_its_findings_most_severe_first_capped() {
    let parsed = parse(report_with(json!({
        "tests": { "status": "pass", "findings": [
            finding("f1", json!({ "severity": "low", "path": null, "line": 0 })),
            finding("f2", json!({ "severity": "high" })),
        ]},
        "complexity": { "status": "issues", "findings": [] },
        "performance": { "status": "issues", "findings": (1..=10).map(|n| finding(&format!("p{n}"), json!({}))).collect::<Vec<_>>() },
    })));
    assert_eq!(parsed["tests"]["status"], "issues");
    assert_eq!(titles(&parsed, "tests"), ["f2", "f1"]);
    assert!(parsed["tests"]["findings"][1].get("path").is_none());
    assert!(parsed["tests"]["findings"][1].get("line").is_none());
    assert_eq!(parsed["complexity"], pass());
    assert_eq!(
        parsed["performance"]["findings"].as_array().unwrap().len(),
        MAX_FINDINGS
    );
}

#[test]
fn cuts_over_long_text_instead_of_failing_the_run() {
    let parsed = parse(report_with(json!({ "risk": {
        "level": "high",
        "clientImpact": "x".repeat(1000),
        "mitigations": (["a", "b", "c", "d", "e", "f"].map(|text| json!({ "text": text }))),
        "concerns": [{ "title": "t".repeat(500), "detail": "d" }],
    }})));
    let impact = parsed["risk"]["clientImpact"].as_str().unwrap();
    assert_eq!(impact.chars().count(), 240);
    assert!(impact.ends_with('…'));
    let texts: Vec<&str> = parsed["risk"]["mitigations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["a", "b", "c", "d", "e"]);
    assert_eq!(
        parsed["risk"]["concerns"][0]["title"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        100
    );
}

#[test]
fn ties_each_mitigation_to_the_risk_it_limits_or_to_none_in_particular() {
    let parsed = parse(report_with(json!({ "risk": {
        "level": "low",
        "clientImpact": "",
        "mitigations": [
            { "text": "Older answer", "addresses": null },
            { "text": "Tests cover the retry", "addresses": "Retry failed uploads", "path": "./src/a.test.ts", "line": 12 },
        ],
        "concerns": [],
    }})));
    assert_eq!(
        parsed["risk"]["mitigations"],
        json!([
            { "text": "Older answer", "addresses": "" },
            { "text": "Tests cover the retry", "addresses": "Retry failed uploads", "path": "src/a.test.ts", "line": 12 },
        ])
    );
}

#[test]
fn orders_concerns_by_severity_and_keeps_the_fix_reading_a_concern_with_neither_as_medium() {
    let parsed = parse(report_with(json!({ "risk": {
        "level": "low",
        "clientImpact": "",
        "mitigations": [],
        "concerns": [
            { "title": "Old shape", "detail": "d" },
            { "title": "Minor", "detail": "d", "severity": "low", "fix": null },
            { "title": "Mic stays live", "detail": "d", "severity": "high", "fix": "Stop it on hide." },
        ],
    }})));
    let got: Vec<(String, String, String)> = parsed["risk"]["concerns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["title"].as_str().unwrap().into(),
                c["severity"].as_str().unwrap().into(),
                c["fix"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "Mic stays live".into(),
                "high".into(),
                "Stop it on hide.".into()
            ),
            ("Old shape".into(), "medium".into(), String::new()),
            ("Minor".into(), "low".into(), String::new()),
        ]
    );
}

fn change(extra: Value) -> Value {
    let mut c = json!({
        "title": "Retry failed uploads",
        "kind": "logic",
        "reach": "core",
        "evidence": "partial",
        "check": "A retry can't upload twice",
        "path": "src/a.ts",
        "line": 4,
    });
    for (k, v) in extra.as_object().unwrap() {
        c[k] = v.clone();
    }
    c
}

fn risk_of(changes: Value) -> Value {
    parse(report_with(
        json!({ "risk": risk_with(json!({ "changes": changes })) }),
    ))["risk"]
        .clone()
}

#[test]
fn risk_scores_the_changes_and_sets_the_level_from_the_band() {
    let risk = risk_of(json!([
        change(json!({})),
        change(json!({ "kind": "passive" }))
    ]));
    assert_eq!(risk["level"], "high");
    assert_eq!(risk["impact"]["band"], 4);
    assert_eq!(risk["impact"]["load"], 4);
    assert_eq!(risk["impact"]["raisedByVolume"], 0);
    let bands: Vec<(String, u64)> = risk["impact"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["kind"].as_str().unwrap().into(),
                c["band"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(bands, [("logic".into(), 4), ("passive".into(), 1)]);
}

#[test]
fn risk_takes_the_stricter_of_the_agents_level_and_the_bands() {
    let level = |agent: &str, extra: Value| {
        parse(report_with(json!({ "risk": risk_with(json!({
            "level": agent,
            "changes": [change(extra)],
        })) })))["risk"]["level"]
            .clone()
    };
    // An agent that saw a failing CI check keeps its level over a small change.
    assert_eq!(
        level(
            "high",
            json!({ "kind": "addition", "reach": "leaf", "evidence": "proven" })
        ),
        "high"
    );
    assert_eq!(
        level("low", json!({ "kind": "logic", "reach": "local" })),
        "medium"
    );
}

#[test]
fn risk_gives_a_high_change_with_nothing_to_check_a_prompt_to_read_it() {
    let risk = risk_of(json!([change(json!({ "check": null }))]));
    assert_eq!(risk["impact"]["changes"][0]["check"], MISSING_CHECK);
}

#[test]
fn risk_clamps_a_count_to_between_1_and_1000() {
    let counts: Vec<Value> = [0, -3, 5000]
        .into_iter()
        .map(|count| {
            risk_of(json!([change(
                json!({ "kind": "passive", "count": count })
            )]))["impact"]["changes"][0]["count"]
                .clone()
        })
        .collect();
    assert_eq!(counts, [json!(1), json!(1), json!(1000)]);
}

#[test]
fn risk_scores_what_the_pr_would_be_with_nothing_proven_beside_what_its_tests_leave() {
    let risk = risk_of(json!([change(json!({
        "reach": "local",
        "evidence": "proven",
        "proof": { "text": "Fails without the retry", "path": "./src/a.test.ts", "line": 9 },
    }))]));
    // Logic in local code: 3 by the table, 2 once proven, 4 with no proof.
    assert_eq!(risk["impact"]["band"], 2);
    assert_eq!(risk["impact"]["potentialBand"], 4);
    assert_eq!(
        risk["impact"]["changes"][0]["proof"],
        json!({ "text": "Fails without the retry", "path": "src/a.test.ts", "line": 9 })
    );
    assert_eq!(risk["impact"]["changes"][0]["fix"], "");
}

#[test]
fn risk_gives_the_same_potential_band_as_the_band_when_nothing_is_proven() {
    let risk = risk_of(json!([change(json!({ "evidence": "unproven" }))]));
    assert_eq!(risk["impact"]["potentialBand"], risk["impact"]["band"]);
}

#[test]
fn risk_keeps_the_agents_level_when_it_listed_no_changes() {
    let risk = risk_of(Value::Null);
    assert_eq!(risk["level"], "low");
    assert!(risk.get("impact").is_none());
}

#[test]
fn risk_scores_and_keeps_every_change_highest_band_first() {
    let mut changes = vec![change(json!({}))];
    changes
        .extend((0..40).map(|_| {
            change(json!({ "kind": "removal", "reach": "local", "evidence": "partial" }))
        }));
    let risk = risk_of(Value::Array(changes));
    assert_eq!(risk["impact"]["load"], 44);
    assert_eq!(risk["impact"]["band"], 5);
    assert_eq!(risk["impact"]["changes"].as_array().unwrap().len(), 41);
    assert_eq!(risk["impact"]["changes"][0]["band"], 4);
}

#[test]
fn risk_lowers_the_level_for_an_internal_only_change() {
    let risk = risk_of(json!([change(
        json!({ "kind": "logic", "reach": "local", "internal": true })
    )]));
    assert_eq!(risk["impact"]["band"], 2);
    assert_eq!(risk["impact"]["changes"][0]["internal"], true);
}

#[test]
fn risk_defaults_a_missing_count_sensitivity_internal_flag_and_check() {
    let risk = risk_of(
        json!([{ "title": "t", "kind": "passive", "reach": "leaf", "evidence": "proven" }]),
    );
    let c = &risk["impact"]["changes"][0];
    assert_eq!(
        (&c["count"], &c["sensitive"], &c["internal"], &c["check"]),
        (&json!(1), &json!(false), &json!(false), &json!(""))
    );
}

fn fails(limits: &ReportLimits, answer: Value) -> bool {
    parse_report(&answer, limits, &mut ReportAudit::default()).is_err()
}

#[test]
fn refuses_values_outside_its_enums_and_missing_sections() {
    assert!(fails(
        &limits(),
        report_with(json!({ "risk": risk_with(json!({ "level": "critical" })) }))
    ));
    assert!(fails(
        &limits(),
        report_with(
            json!({ "tests": { "status": "issues", "findings": [finding("t", json!({ "severity": "blocker" }))] } })
        )
    ));
    let mut partial = report_with(json!({}));
    partial.as_object_mut().unwrap().remove("comments");
    assert!(fails(&limits(), partial));
}

fn flow() -> Value {
    json!({
        "title": "How uploads retry", "explanation": "e",
        "nodes": [
            { "id": "upload()", "kind": "function", "file": "src/a.ts", "line": 4, "endLine": 9 },
            { "id": "Failed?", "kind": "decision", "file": null, "line": null, "endLine": null },
        ],
        "edges": [{ "from": "upload()", "to": "Failed?", "kind": "calls" }],
    })
}

#[test]
fn asks_for_only_the_picked_sections_and_drops_any_it_wasnt_asked_for() {
    let picked = limits_for(vec![ReportSection::Tests, ReportSection::Flow]);
    let parsed = parse_with(&picked, report_with(json!({ "flow": flow() }))).0;
    let mut keys: Vec<&String> = parsed.keys().collect();
    keys.sort();
    assert_eq!(keys, ["flow", "tests"]);
    assert_eq!(parsed["flow"]["title"], "How uploads retry");
    assert!(fails(&picked, report_with(json!({}))));
    // Only the picked sections are required of the answer.
    let mut required: Vec<String> =
        serde_json::from_value(report_schema(&picked)["required"].clone()).unwrap();
    required.sort();
    assert_eq!(required, ["flow", "tests"]);
}

#[test]
fn asks_for_the_summary_and_must_reads_together_as_one_section() {
    let picked = limits_for(vec![ReportSection::Summary]);
    let parsed = parse_with(
        &picked,
        report_with(json!({ "mustRead": [{ "path": "src/a.ts", "reason": "core" }] })),
    )
    .0;
    let mut keys: Vec<&String> = parsed.keys().collect();
    keys.sort();
    assert_eq!(keys, ["mustRead", "summary"]);
    assert_eq!(parsed["mustRead"][0]["path"], "src/a.ts");
    let mut required: Vec<String> =
        serde_json::from_value(report_schema(&picked)["required"].clone()).unwrap();
    required.sort();
    assert_eq!(required, ["mustRead", "summary"]);
}

#[test]
fn keeps_the_simpler_way_only_when_the_rating_says_there_is_one() {
    let picked = ReportLimits {
        checkout_dir: Some("/tmp/co".into()),
        ..limits_for(vec![ReportSection::Approach])
    };
    let approach =
        |value: Value| parse_with(&picked, json!({ "approach": value })).0["approach"].clone();
    assert_eq!(
        approach(json!({
            "rating": "simpler", "reason": "r", "alternative": "Reuse the upload queue.",
            "path": "/tmp/co/src/queue.ts", "line": 4,
        })),
        json!({
            "rating": "simpler", "reason": "r", "alternative": "Reuse the upload queue.",
            "path": "src/queue.ts", "line": 4,
        })
    );
    let no_simpler = approach(json!({
        "rating": "no-simpler", "reason": "r", "alternative": "stray", "path": "src/a.ts",
    }));
    assert_eq!(no_simpler["alternative"], "");
    assert!(no_simpler.get("path").is_none());
    let unrated =
        approach(json!({ "rating": "unrated", "reason": "failed", "alternative": "stray" }));
    assert_eq!(
        (&unrated["rating"], &unrated["alternative"]),
        (&json!("unrated"), &json!(""))
    );
    let much = approach(
        json!({ "rating": "much-simpler", "reason": "r", "alternative": "Reuse it.", "line": 2 }),
    );
    assert_eq!(
        (&much["alternative"], &much["line"]),
        (&json!("Reuse it."), &json!(2))
    );
}

/// A flow answer as the report keeps it, checked against a diff that changes `src/a.ts` 5-6 and
/// has only part of `src/cut.ts`, where it changes line 1.
fn checked_flow(nodes: Value, edges: Value) -> Value {
    let picked = ReportLimits {
        checkout_dir: Some("/tmp/co".into()),
        ..limits_for(vec![ReportSection::Flow])
    };
    let answer = json!({ "title": "t", "explanation": "e", "nodes": nodes, "edges": edges });
    let mut flow = parse_with(&picked, json!({ "flow": answer })).0["flow"].clone();
    let changed = [
        ("src/a.ts".to_string(), vec![(5, 6)]),
        ("src/cut.ts".to_string(), vec![(1, 1)]),
    ];
    let partial = ["src/cut.ts".to_string()];
    mark_changed_steps(&mut flow, &changed.into(), &partial.into()).unwrap();
    flow
}

#[test]
fn doesnt_call_a_step_unchanged_when_its_files_diff_is_cut_short() {
    let flow = checked_flow(
        json!([
            { "id": "seen", "kind": "function", "file": "src/cut.ts", "line": 1 },
            { "id": "unseen", "kind": "function", "file": "src/cut.ts", "line": 900 },
        ]),
        json!([]),
    );
    let nodes = &flow["graph"]["nodes"];
    assert_eq!(nodes[0]["changed"], true);
    assert_eq!(nodes[1].get("changed"), None);
}

#[test]
fn marks_a_flows_steps_changed_by_the_diff_never_by_the_agents_word() {
    let flow = checked_flow(
        json!([
            { "id": "claimed", "kind": "function", "file": "src/a.ts", "line": 20, "changed": true },
            { "id": "upload()", "kind": "function", "file": "/tmp/co/src/a.ts", "line": 4, "endLine": 9 },
            { "id": "Failed?", "kind": "decision", "file": null, "line": null, "endLine": null },
        ]),
        json!([
            { "from": "claimed", "to": "upload()", "kind": "calls" },
            { "from": "upload()", "to": "Failed?", "kind": "yes" },
        ]),
    );
    assert_eq!(
        flow,
        json!({
            "title": "t", "explanation": "e", "mermaid": "",
            "graph": {
                "nodes": [
                    { "id": "claimed", "kind": "function", "file": "src/a.ts", "line": 20, "changed": false },
                    {
                        "id": "upload()", "kind": "function", "file": "src/a.ts", "line": 4,
                        "endLine": 9, "changed": true,
                    },
                    { "id": "Failed?", "kind": "decision", "changed": false },
                ],
                "edges": [
                    { "from": "claimed", "to": "upload()", "kind": "calls" },
                    { "from": "upload()", "to": "Failed?", "kind": "yes" },
                ],
            },
        })
    );
}

#[test]
fn asks_a_flows_agent_where_each_steps_code_is() {
    let picked = limits_for(vec![ReportSection::Flow]);
    let schema = section_answer_schema(ReportSection::Flow, &picked);
    let mut required: Vec<String> =
        serde_json::from_value(schema["properties"]["nodes"]["items"]["required"].clone()).unwrap();
    required.sort();
    assert_eq!(required, ["endLine", "file", "id", "kind", "line"]);
}

#[test]
fn keeps_the_changed_steps_of_a_flow_with_too_many() {
    let mut nodes: Vec<Value> = (0..MAX_DIAGRAM_NODES)
        .map(|i| json!({ "id": format!("step {i}"), "kind": "function" }))
        .collect();
    nodes.push(json!({ "id": "last", "kind": "function", "file": "src/a.ts", "line": 5 }));
    let flow = checked_flow(json!(nodes), json!([]));
    let kept = flow["graph"]["nodes"].as_array().unwrap();
    assert_eq!(kept.len(), MAX_DIAGRAM_NODES);
    assert_eq!(kept.last().unwrap()["id"], "last");
}

#[test]
fn cuts_a_long_step_name_the_same_way_where_an_arrow_names_it() {
    let long = "x".repeat(FLOW_ID_CHARS + 50);
    let flow = checked_flow(
        json!([{ "id": long, "kind": "function" }, { "id": "b", "kind": "function" }, { "id": " ", "kind": "k" }]),
        json!([
            { "from": long, "to": "b", "kind": "calls" },
            { "from": "", "to": "b", "kind": "calls" },
            { "from": "b", "to": "b()", "kind": "calls" },
        ]),
    );
    let nodes = flow["graph"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(
        nodes[0]["id"].as_str().unwrap().chars().count(),
        FLOW_ID_CHARS
    );
    assert_eq!(flow["graph"]["edges"].as_array().unwrap().len(), 1);
    assert_eq!(flow["graph"]["edges"][0]["from"], nodes[0]["id"]);
}

#[test]
fn keeps_no_graph_when_there_is_no_flow_to_draw() {
    assert_eq!(
        checked_flow(json!([]), json!([])),
        json!({ "title": "t", "explanation": "e", "mermaid": "" })
    );
}

#[test]
fn strips_a_section_it_didnt_ask_for_unread_so_a_malformed_one_cant_fail_the_run() {
    let picked = limits_for(vec![ReportSection::Flow]);
    let parsed = parse_with(
        &picked,
        json!({
            "summary": "s",
            "mustRead": [],
            "flow": flow(),
            "tests": { "status": "ok", "findings": "not a list" },
            "risk": { "level": "extreme" },
        }),
    )
    .0;
    assert_eq!(parsed.keys().collect::<Vec<_>>(), ["flow"]);
    // Claude Code is shown only the fields to write.
    let sent = report_schema(&picked);
    assert_eq!(
        sent["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["flow"]
    );
}

#[test]
fn gives_claude_code_its_limits_as_descriptions_never_as_bounds_it_would_enforce() {
    let schema = report_schema(&limits());
    let sent = schema.to_string();
    // Claude Code rejects output breaking a maxLength/maxItems, and a model can
    // refuse to shorten its answer, ending the run with no report at all.
    assert!(!sent.contains("maxLength"));
    assert!(!sent.contains("maxItems"));
    assert_eq!(
        schema["properties"]["summary"]["description"],
        "At most 10 words."
    );
    assert_eq!(
        schema["properties"]["mustRead"]["description"],
        format!("At most {MAX_MUST_READ} items.")
    );
    assert_eq!(
        schema["properties"]["mustRead"]["items"]["properties"]["flags"]["description"],
        format!("At most {MAX_MUST_READ_FLAGS} items.")
    );
    assert_eq!(
        schema["properties"]["risk"]["properties"]["level"]["enum"],
        json!(["low", "medium", "high"])
    );
    assert!(
        schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("comments"))
    );
    // The fields only older reports have, and the server's own mark, aren't asked for.
    for gone in ["\"purpose\"", "\"why\"", "\"noLine\""] {
        assert!(!sent.contains(gone), "{gone}");
    }
    // Every section's part schema is one a run can be handed.
    for section in REPORT_SECTIONS {
        let part = section_answer_schema(section, &limits()).to_string();
        assert!(
            !part.contains("maxLength") && !part.contains("$schema"),
            "{section:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Must-read flags a finding already reports
// ---------------------------------------------------------------------------

const RETRY: &str = "retry count never decremented, check the loop ends";

fn flagged(flags: Value, path: &str) -> Value {
    json!([{ "path": path, "reason": "core", "flags": flags }])
}

fn quality(title: &str, line: u64, path: &str) -> Value {
    json!({ "status": "issues", "findings": [finding(title, json!({ "path": path, "line": line }))] })
}

fn kept_notes(overrides: Value, sections: Vec<ReportSection>) -> Vec<String> {
    parse_with(&limits_for(sections), report_with(overrides)).0["mustRead"][0]["flags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["note"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn drops_a_flag_a_check_finding_reports_within_a_few_lines_and_records_it() {
    let (parsed, audit) = parse_with(
        &limits(),
        report_with(json!({
            "mustRead": flagged(json!([
                { "note": RETRY, "line": 20 },
                { "note": "cache key ignores the locale", "line": 40 },
            ]), "src/a.ts"),
            "quality": quality("Retry count is never decremented", 17, "src/a.ts"),
        })),
    );
    assert_eq!(
        parsed["mustRead"][0]["flags"],
        json!([{ "note": "cache key ignores the locale", "line": 40 }])
    );
    assert_eq!(
        audit.dropped_flags,
        [DroppedFlag {
            path: "src/a.ts".into(),
            line: 20,
            note: RETRY.into()
        }]
    );
}

#[test]
fn drops_a_flag_a_risk_concern_reports() {
    let notes = kept_notes(
        json!({
            "mustRead": flagged(json!([{ "note": RETRY, "line": 18 }]), "src/a.ts"),
            "risk": {
                "level": "medium",
                "clientImpact": "Uploads can hang.",
                "mitigations": [],
                "concerns": [{ "title": "Retry count is never decremented", "detail": "d", "path": "src/a.ts", "line": 17 }],
            },
        }),
        default_sections(),
    );
    assert!(notes.is_empty());
}

#[test]
fn drops_a_flag_an_unfinished_work_gap_reports() {
    let notes = kept_notes(
        json!({
            "mustRead": flagged(json!([{ "note": RETRY, "line": 18 }]), "src/a.ts"),
            "claims": {
                "items": [],
                "gaps": [finding("Retry count is never decremented", json!({ "path": "src/a.ts", "line": 17 }))],
            },
        }),
        default_sections(),
    );
    assert!(notes.is_empty());
}

#[test]
fn drops_a_flag_a_high_impact_change_reports_but_not_one_a_low_impact_change_does() {
    let with_change = |kind: &str| {
        kept_notes(
            json!({
                "mustRead": flagged(json!([{ "note": RETRY, "line": 18 }]), "src/a.ts"),
                "risk": {
                    "level": "low",
                    "clientImpact": "Uploads can hang.",
                    "mitigations": [],
                    "concerns": [],
                    "changes": [{
                        "title": "Retry count is never decremented",
                        "kind": kind, "reach": "core", "evidence": "partial",
                        "check": "c", "path": "src/a.ts", "line": 17,
                    }],
                },
            }),
            default_sections(),
        )
    };
    assert!(with_change("logic").is_empty());
    assert_eq!(with_change("passive"), [RETRY]);
}

#[test]
fn still_drops_a_flag_when_the_run_wasnt_asked_for_risk() {
    let notes = kept_notes(
        json!({
            "mustRead": flagged(json!([{ "note": RETRY, "line": 18 }]), "src/a.ts"),
            "quality": quality("Retry count is never decremented", 17, "src/a.ts"),
        }),
        vec![ReportSection::Summary, ReportSection::Quality],
    );
    assert!(notes.is_empty());
}

#[test]
fn caps_the_flags_left_once_duplicates_are_gone() {
    let notes = kept_notes(
        json!({
            "mustRead": flagged(json!([
                { "note": RETRY, "line": 17 },
                { "note": "first", "line": 30 },
                { "note": "second", "line": 40 },
                { "note": "third", "line": 50 },
                { "note": "fourth", "line": 60 },
            ]), "src/a.ts"),
            "quality": quality("Retry count is never decremented", 17, "src/a.ts"),
        }),
        default_sections(),
    );
    assert_eq!(notes, ["first", "second", "third"]);
}

#[test]
fn reads_only_a_few_flags_past_the_cap_so_the_audit_of_dropped_ones_stays_small() {
    let flags: Vec<Value> = (0..20)
        .map(|_| json!({ "note": RETRY, "line": 17 }))
        .collect();
    let (_, audit) = parse_with(
        &limits(),
        report_with(json!({
            "mustRead": flagged(Value::Array(flags), "src/a.ts"),
            "quality": quality("Retry count is never decremented", 17, "src/a.ts"),
        })),
    );
    assert_eq!(audit.dropped_flags.len(), 2 * MAX_MUST_READ_FLAGS);
}

#[test]
fn keeps_a_flag_that_differs_in_place_or_wording() {
    let check = quality("Retry count is never decremented", 17, "src/a.ts");
    let notes = |flags: Value, path: &str| {
        kept_notes(
            json!({ "mustRead": flagged(flags, path), "quality": check.clone() }),
            default_sections(),
        )
    };
    // More than NEARBY_LINES away.
    assert_eq!(
        notes(json!([{ "note": RETRY, "line": 21 }]), "src/a.ts"),
        [RETRY]
    );
    // On the same line, about something else.
    let other = "cache key ignores the locale";
    assert_eq!(
        notes(json!([{ "note": other, "line": 17 }]), "src/a.ts"),
        [other]
    );
    // The same words, in another file.
    assert_eq!(
        notes(json!([{ "note": RETRY, "line": 17 }]), "src/b.ts"),
        [RETRY]
    );
    // No line to place it by.
    assert_eq!(notes(json!([{ "note": RETRY }]), "src/a.ts"), [RETRY]);
}

#[test]
fn the_audit_is_kept_only_when_something_was_dropped() {
    assert!(ReportAudit::default().is_empty());
    let dropped = DroppedDuplicate {
        section: ReportSection::Tests,
        kept_in: ReportSection::Quality,
        title: "t".into(),
        path: "a".into(),
        line: 1,
    };
    assert!(
        !ReportAudit {
            dropped_duplicates: vec![dropped],
            ..Default::default()
        }
        .is_empty()
    );
    assert!(
        !ReportAudit {
            dropped_must_reads: vec!["a".into()],
            ..Default::default()
        }
        .is_empty()
    );
    assert!(
        !ReportAudit {
            dropped_flags: vec![DroppedFlag {
                path: "a".into(),
                line: 1,
                note: "n".into()
            }],
            ..Default::default()
        }
        .is_empty()
    );
}

// ---------------------------------------------------------------------------
// Duplicate findings across checks
// ---------------------------------------------------------------------------

fn issues(findings: Vec<Value>) -> Value {
    json!({ "status": "issues", "findings": findings })
}

fn at(title: &str, line: u64, path: &str) -> Value {
    finding(title, json!({ "path": path, "line": line }))
}

#[test]
fn keeps_a_problem_the_malicious_intent_check_also_reported_under_that_check() {
    let token = || at("Hard-coded admin token bypasses auth", 12, "src/a.ts");
    let (parsed, audit) = parse_with(
        &limits(),
        report_with(json!({ "quality": issues(vec![token()]), "malice": issues(vec![token()]) })),
    );
    assert_eq!(titles(&parsed, "malice").len(), 1);
    assert_eq!(parsed["quality"], pass());
    assert_eq!(audit.dropped_duplicates.len(), 1);
    assert_eq!(
        (
            audit.dropped_duplicates[0].section,
            audit.dropped_duplicates[0].kept_in
        ),
        (ReportSection::Quality, ReportSection::Malice)
    );
}

#[test]
fn keeps_a_finding_in_the_first_section_to_report_it_and_records_the_rest() {
    let (parsed, audit) = parse_with(
        &limits(),
        report_with(json!({
            "quality": issues(vec![at("rename does not validate the new label name", 38, "src/a.ts")]),
            "tests": issues(vec![
                at("rename does not validate and has no test", 40, "src/a.ts"),
                at("rename does not validate the new label name", 40, "src/b.ts"),
                at("usedLabels has no tests", 43, "src/a.ts"),
            ]),
            "performance": issues(vec![at("N+1 query loop in usedLabels", 46, "src/a.ts")]),
            "complexity": issues(vec![
                at("usedLabels runs one query per name in a loop", 46, "src/a.ts"),
                // Same section, same place: one agent wrote both, so both stay.
                at("Factory wraps a trivial class", 19, "src/a.ts"),
                at("Factory wraps a trivial class", 19, "src/a.ts"),
                finding("no location", json!({})),
            ]),
            // Next to the rename finding, but a different problem.
            "comments": issues(vec![at("Docstring says null but it throws", 36, "src/a.ts")]),
        })),
    );
    assert!(titles(&parsed, "quality").is_empty());
    assert_eq!(
        titles(&parsed, "tests"),
        [
            "rename does not validate and has no test",
            "rename does not validate the new label name",
            "usedLabels has no tests",
        ]
    );
    assert_eq!(
        titles(&parsed, "performance"),
        ["N+1 query loop in usedLabels"]
    );
    assert_eq!(
        titles(&parsed, "complexity"),
        [
            "Factory wraps a trivial class",
            "Factory wraps a trivial class",
            "no location"
        ]
    );
    assert_eq!(
        titles(&parsed, "comments"),
        ["Docstring says null but it throws"]
    );
    assert_eq!(
        audit.dropped_duplicates,
        [
            DroppedDuplicate {
                section: ReportSection::Complexity,
                kept_in: ReportSection::Performance,
                title: "usedLabels runs one query per name in a loop".into(),
                path: "src/a.ts".into(),
                line: 46,
            },
            DroppedDuplicate {
                section: ReportSection::Quality,
                kept_in: ReportSection::Tests,
                title: "rename does not validate the new label name".into(),
                path: "src/a.ts".into(),
                line: 38,
            },
        ]
    );
}

#[test]
fn keeps_a_bug_over_the_same_problem_in_tests_quality_or_improvements_which_cant_block() {
    let one = |title: &str, line| issues(vec![at(title, line, "src/a.ts")]);
    let (parsed, audit) = parse_with(
        &limits(),
        report_with(json!({
            "bugs": one("saveFeedback: a second save drops the first", 20),
            "tests": one("saveFeedback second save has no test", 21),
            "quality": one("saveFeedback second save is not awaited", 20),
            "improvements": one("saveFeedback: queue saves so a second save waits", 22),
        })),
    );
    assert_eq!(
        titles(&parsed, "bugs"),
        ["saveFeedback: a second save drops the first"]
    );
    let pairs: Vec<_> = audit
        .dropped_duplicates
        .iter()
        .map(|d| (d.section, d.kept_in))
        .collect();
    use ReportSection as S;
    assert_eq!(
        pairs,
        [
            (S::Tests, S::Bugs),
            (S::Quality, S::Bugs),
            (S::Improvements, S::Bugs)
        ]
    );
}

#[test]
fn shows_a_problem_once_when_a_bug_a_gap_and_a_risk_concern_all_report_it() {
    // Titles from a real run, where all three cited the same line.
    let at = |title: &str, severity: &str| {
        finding(
            title,
            json!({ "path": "src/a.ts", "line": 237, "severity": severity }),
        )
    };
    let (parsed, audit) = parse_with(
        &limits(),
        report_with(json!({
            "claims": {
                "items": [{
                    "claim": "Guardrail-blocked replies and action-only cards are skipped",
                    "source": "description",
                    "status": "partial",
                    "evidence": "e",
                    "path": "src/a.ts",
                    "line": 248,
                }],
                "gaps": [at("Empty-reply 0.0 branch precedes the guardrail-blocked skip", "medium")],
            },
            "risk": {
                "level": "low",
                "clientImpact": "None: internal only.",
                "mitigations": [],
                "concerns": [at("Guardrail-blocked turns with no reply text now count as Grounded failures", "high")],
            },
            "bugs": issues(vec![at(
                "`grounded`: a guardrail-blocked turn with no reply text scores 0.0, not unscored",
                "medium",
            )]),
        })),
    );
    let bug = &parsed["bugs"]["findings"][0];
    assert_eq!(bug["alsoIn"], json!(["gaps", "concerns"]));
    assert_eq!(bug["severity"], "high", "keeps the concern's severity");
    assert_eq!(parsed["claims"]["gaps"], json!([]));
    assert_eq!(parsed["risk"]["concerns"], json!([]));
    // The claim is a verdict, so it stays, pointing at the bug.
    assert_eq!(parsed["claims"]["items"][0]["coveredBy"], "bugs");
    let pairs: Vec<_> = audit
        .dropped_duplicates
        .iter()
        .map(|d| (d.section, d.kept_in))
        .collect();
    use ReportSection as S;
    assert_eq!(pairs, [(S::Claims, S::Bugs), (S::Risk, S::Bugs)]);
}

#[test]
fn keeps_every_checks_findings_through_the_dedupe() {
    for section in super::CHECK_SECTIONS {
        let key = section.as_str();
        let report: Report = json!({
            key: issues(vec![at("Only finding", 3, "src/a.ts")]),
        })
        .as_object()
        .unwrap()
        .clone();
        let deduped = dedupe_findings(&report, &mut ReportAudit::default());
        assert_eq!(titles(&deduped, key), ["Only finding"], "{key}");
    }
}

fn report_of(value: Value) -> Report {
    value.as_object().unwrap().clone()
}

fn unmet_claim(text: &str, line: u64) -> Value {
    json!({
        "claim": text,
        "source": "description",
        "status": "partial",
        "evidence": "e",
        "path": "src/a.ts",
        "line": line,
    })
}

#[test]
fn works_out_covered_by_again_rather_than_trusting_a_stored_answer() {
    // Stored covered by a gap that the claims answer shown now doesn't have.
    let mut claim = unmet_claim("Guardrail-blocked replies are skipped", 10);
    claim["coveredBy"] = json!("gaps");
    let report = report_of(json!({
        "claims": { "items": [claim], "gaps": [] },
        "bugs": issues(vec![at("Retry runs past the time limit", 10, "src/a.ts")]),
    }));
    let deduped = dedupe_findings(&report, &mut ReportAudit::default());
    assert!(deduped["claims"]["items"][0].get("coveredBy").is_none());
}

#[test]
fn points_a_claim_at_the_bug_its_gap_was_folded_into() {
    // The gap says what the claim says; the bug says it in other words.
    let report = report_of(json!({
        "claims": {
            "items": [unmet_claim("Guardrail-blocked replies are skipped", 248)],
            "gaps": [at("Empty-reply branch runs before the guardrail-blocked replies skip", 237, "src/a.ts")],
        },
        "bugs": issues(vec![at("Empty-reply branch scores turns 0.0 before the check", 237, "src/a.ts")]),
    }));
    let deduped = dedupe_findings(&report, &mut ReportAudit::default());
    assert_eq!(deduped["claims"]["gaps"], json!([]));
    assert_eq!(deduped["claims"]["items"][0]["coveredBy"], "bugs");
}

#[test]
fn gives_the_same_report_when_cross_checked_again() {
    let at = |title: &str, severity: &str| {
        finding(
            title,
            json!({ "path": "src/a.ts", "line": 237, "severity": severity }),
        )
    };
    let (parsed, _) = parse_with(
        &limits(),
        report_with(json!({
            "claims": {
                "items": [],
                "gaps": [at("Empty-reply 0.0 branch precedes the guardrail-blocked skip", "medium")],
            },
            "bugs": issues(vec![at(
                "`grounded`: a guardrail-blocked turn with no reply text scores 0.0, not unscored",
                "low",
            )]),
        })),
    );
    let again = cross_check(&parsed, &mut ReportAudit::default());
    assert_eq!(again, parsed);
}

#[test]
fn keeps_a_check_finding_over_a_risk_concern_so_it_still_counts_toward_the_verdict() {
    let at = |title: &str, severity: &str| {
        finding(
            title,
            json!({ "path": "src/a.ts", "line": 290, "severity": severity }),
        )
    };
    let (parsed, _) = parse_with(
        &limits(),
        report_with(json!({
            "risk": {
                "level": "low",
                "clientImpact": "None: internal only.",
                "mitigations": [],
                "concerns": [at("Judge timeouts leave replies unscored with no log", "medium")],
            },
            "tests": issues(vec![at("Judge timeouts abstain silently with no log or test", "high")]),
        })),
    );
    let kept = &parsed["tests"]["findings"][0];
    assert_eq!(kept["severity"], "high");
    assert_eq!(kept["alsoIn"], json!(["concerns"]));
    assert_eq!(parsed["risk"]["concerns"], json!([]));
}

#[test]
fn leaves_an_unmet_claim_its_draft_when_only_a_milder_finding_or_an_idea_says_the_same() {
    let claim = |status: &str| {
        json!({
            "claim": "Guardrail-blocked replies are skipped",
            "source": "description",
            "status": status,
            "evidence": "e",
            "path": "src/a.ts",
            "line": 10,
        })
    };
    let similar = |severity: &str| {
        finding(
            "Guardrail-blocked replies are scored",
            json!({ "path": "src/a.ts", "line": 10, "severity": severity }),
        )
    };
    let covered_by = |status: &str, overrides: Value| {
        let mut answer = json!({ "claims": { "items": [claim(status)], "gaps": [] } });
        for (k, v) in overrides.as_object().unwrap() {
            answer[k] = v.clone();
        }
        parse_with(&limits(), report_with(answer)).0["claims"]["items"][0]
            .get("coveredBy")
            .cloned()
    };
    // A missing claim drafts as high, so a medium finding doesn't stand in for it.
    assert_eq!(
        covered_by(
            "missing",
            json!({ "bugs": issues(vec![similar("medium")]) })
        ),
        None
    );
    assert_eq!(
        covered_by("missing", json!({ "bugs": issues(vec![similar("high")]) })),
        Some(json!("bugs"))
    );
    assert_eq!(
        covered_by(
            "partial",
            json!({ "quality": issues(vec![similar("low")]) })
        ),
        None
    );
    // A follow-up idea never stands in for an unmet claim.
    assert_eq!(
        covered_by(
            "partial",
            json!({ "improvements": issues(vec![similar("high")]) })
        ),
        None
    );
}

#[test]
fn leaves_an_unmet_claim_uncovered_when_no_finding_in_its_file_says_the_same() {
    let (parsed, _) = parse_with(
        &limits(),
        report_with(json!({
            "claims": {
                "items": [{
                    "claim": "Guardrail-blocked replies are skipped",
                    "source": "description",
                    "status": "partial",
                    "evidence": "e",
                    "path": "src/a.ts",
                    "line": 10,
                }],
                "gaps": [],
            },
            "bugs": issues(vec![
                finding("Guardrail-blocked replies are scored", json!({ "path": "src/b.ts", "line": 10 })),
                finding("Retry runs past the time limit", json!({ "path": "src/a.ts", "line": 10 })),
            ]),
        })),
    );
    assert!(parsed["claims"]["items"][0].get("coveredBy").is_none());
}

#[test]
fn tells_the_same_problem_from_a_different_one_at_the_same_place() {
    // Pairs a real run's checks reported within three lines of each other.
    let same = [
        (
            "Test mocks the module under test and proves nothing",
            "Validation test mocks the module under test",
        ),
        (
            "rename does not validate the new label name",
            "rename does not validate and has no test",
        ),
        (
            "Test mocks the module under test and proves nothing",
            "Test mocks the module it claims to test",
        ),
        (
            "N+1 queries with full-row selects in usedLabels",
            "N+1 queries to find used labels",
        ),
    ];
    let different = [
        (
            "usedLabels has no tests",
            "N+1 full-row memory queries inside loop in usedLabels",
        ),
        (
            "No test for rejecting invalid label names",
            "Docstring says returns null but function throws",
        ),
        (
            "usedLabels has no tests",
            "Missing why for matching labels against memory content",
        ),
        (
            "usedLabels is untested",
            "N+1 queries with full-row selects in usedLabels",
        ),
        (
            "usedLabels matches labels against memory content",
            "N+1 queries with full-row selects in usedLabels",
        ),
        (
            "Rename validation has no test",
            "rename does not validate the new label name",
        ),
    ];
    for (a, b) in same {
        assert!(similar_titles(a, b), "{a} / {b}");
    }
    for (a, b) in different {
        assert!(!similar_titles(a, b), "{a} / {b}");
    }
}

#[test]
fn what_the_reviewer_agreed_with_is_known_by_its_file_and_title_wherever_it_is() {
    let item =
        |path: &str, line: u64, title: &str| json!({ "path": path, "line": line, "title": title });
    let agreed = item("a.ts", 4, "Typo");
    assert!(alike(&item("a.ts", 90, "Typo"), &agreed));
    assert!(!alike(&item("b.ts", 4, "Typo"), &agreed));
    assert!(!alike(
        &item("a.ts", 4, "The lock is never released"),
        &agreed
    ));
}

#[test]
fn paths_are_made_relative_to_the_checkout_before_must_reads_are_matched_and_duplicates_found() {
    let root = "/work/checkout";
    let picked = ReportLimits {
        checkout_dir: Some(format!("{root}/")),
        ..limits()
    };
    let (parsed, audit) = parse_with(
        &picked,
        report_with(json!({
            "mustRead": [{
                "path": format!("{root}/src/a.ts"),
                "reason": "core",
                "flags": [{ "note": "uploads retried forever, check the limit", "line": 9 }],
            }],
            "risk": {
                "level": "medium",
                "clientImpact": "Uploads can hang.",
                "mitigations": [],
                "concerns": [{ "title": "Uploads are retried forever", "detail": "d", "path": format!("{root}/src/a.ts"), "line": 9 }],
            },
            "quality": issues(vec![at("retry loop never stops", 5, "./src/a.ts")]),
            "complexity": issues(vec![at("retry loop never stops", 6, &format!("{root}/src/a.ts"))]),
        })),
    );
    assert_eq!(parsed["mustRead"][0]["path"], "src/a.ts");
    // The concern's absolute path still matches the must-read's flag.
    assert_eq!(parsed["mustRead"][0]["flags"], json!([]));
    assert_eq!(
        audit.dropped_flags,
        [DroppedFlag {
            path: "src/a.ts".into(),
            line: 9,
            note: "uploads retried forever, check the limit".into()
        }]
    );
    assert_eq!(parsed["complexity"]["findings"][0]["path"], "src/a.ts");
    assert_eq!(parsed["quality"]["findings"], json!([]));
    assert_eq!(audit.dropped_duplicates.len(), 1);
}

// ---------------------------------------------------------------------------
// The change map and claims
// ---------------------------------------------------------------------------

fn theme(title: &str, cohesion: &str, paths: &[&str], question: &str) -> Value {
    json!({
        "title": title,
        "description": "d",
        "risk": "medium",
        "cohesion": cohesion,
        "question": question,
        "files": paths.iter().map(|p| json!({ "path": p })).collect::<Vec<_>>(),
    })
}

fn with(mut value: Value, extra: Value) -> Value {
    for (k, v) in extra.as_object().unwrap() {
        value[k] = v.clone();
    }
    value
}

fn change_map(limits: &ReportLimits, themes: Vec<Value>) -> Value {
    parse_with(
        limits,
        json!({ "changeMap": { "intent": "Retry failed uploads.", "themes": themes } }),
    )
    .0["changeMap"]
        .clone()
}

#[test]
fn change_map_keeps_why_a_theme_is_risky_and_the_proof_against_it_and_puts_no_risk_themes_last() {
    let mut proofs = vec![
        json!({ "text": "A retry after success is a no-op", "path": "./src/a.test.ts", "line": 3 }),
    ];
    proofs.extend(["b", "c", "d", "e"].map(|t| json!({ "text": t })));
    let map = change_map(
        &limits_for(vec![ReportSection::ChangeMap]),
        vec![
            with(
                theme("Docs", "core", &["src/c.ts"], ""),
                json!({ "risk": "none" }),
            ),
            with(
                theme("Wire the option", "core", &["src/b.ts"], ""),
                json!({ "risk": "low", "proofs": null }),
            ),
            with(
                theme("Retry uploads", "core", &["src/a.ts"], ""),
                json!({
                    "risk": "high",
                    "riskWhy": "A retry that repeats a finished upload stores the file twice.",
                    "proofs": proofs,
                    "unmitigated": "Add a test for a retry after a timeout.",
                }),
            ),
        ],
    );
    let themes = map["themes"].as_array().unwrap();
    let risks: Vec<&str> = themes.iter().map(|t| t["risk"].as_str().unwrap()).collect();
    assert_eq!(risks, ["high", "low", "none"]);
    // At most four proofs; none given reads as an empty list.
    assert_eq!(themes[0]["proofs"].as_array().unwrap().len(), 4);
    assert_eq!(themes[1]["proofs"], json!([]));
    assert_eq!(
        themes[0]["riskWhy"],
        "A retry that repeats a finished upload stores the file twice."
    );
    assert_eq!(
        themes[0]["unmitigated"],
        "Add a test for a retry after a timeout."
    );
    assert_eq!(
        themes[0]["proofs"][0],
        json!({ "text": "A retry after success is a no-op", "path": "src/a.test.ts", "line": 3 })
    );
}

#[test]
fn change_map_keeps_an_outlier_that_shares_a_file_with_the_core_orders_themes_and_asks_only_outliers()
 {
    let picked = ReportLimits {
        checkout_dir: Some("/work".into()),
        ..limits_for(vec![ReportSection::ChangeMap])
    };
    let map = change_map(
        &picked,
        vec![
            // A few lines inside a file the core also changes: still its own theme.
            with(
                theme("Bump the timeout", "outlier", &[], ""),
                json!({ "files": [{ "path": "/work/src/a.ts", "lines": { "start": 40, "end": 41 } }] }),
            ),
            theme("Tests", "supporting", &["src/b.ts", "src/b.ts"], "Why?"),
            // Listed twice and with a path outside the change: each kept once, the other dropped.
            theme(
                "Retry uploads",
                "core",
                &["src/a.ts", "src/a.ts", "src/elsewhere.ts"],
                "",
            ),
            theme("Only unchanged files", "core", &["src/elsewhere.ts"], ""),
        ],
    );
    let full = |title: &str, cohesion: &str, question: &str, files: Value| {
        json!({
            "title": title, "description": "d", "risk": "medium", "cohesion": cohesion,
            "question": question, "riskWhy": "", "proofs": [], "unmitigated": "", "files": files,
        })
    };
    assert_eq!(
        map,
        json!({
            "intent": "Retry failed uploads.",
            "themes": [
                full("Retry uploads", "core", "", json!([{ "path": "src/a.ts" }])),
                full("Tests", "supporting", "", json!([{ "path": "src/b.ts" }])),
                // The agent left it empty; an outlier always gets something to ask.
                full("Bump the timeout", "outlier", "Why is \"Bump the timeout\" part of this PR?",
                    json!([{ "path": "src/a.ts", "lines": { "start": 40, "end": 41 } }])),
            ],
            "unmapped": ["src/c.ts"],
        })
    );
}

#[test]
fn change_map_orders_themes_riskiest_first_within_each_kind() {
    let map = change_map(
        &limits_for(vec![ReportSection::ChangeMap]),
        vec![
            with(
                theme("Low", "core", &["src/a.ts"], ""),
                json!({ "risk": "low" }),
            ),
            with(
                theme("High", "core", &["src/b.ts"], ""),
                json!({ "risk": "high" }),
            ),
        ],
    );
    let order: Vec<&str> = map["themes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["High", "Low"]);
}

#[test]
fn claims_make_cited_paths_relative_to_the_checkout() {
    let picked = ReportLimits {
        checkout_dir: Some("/work".into()),
        ..limits_for(vec![ReportSection::Claims])
    };
    let parsed = parse_with(
        &picked,
        json!({ "claims": {
            "items": [{
                "claim": "Retries uploads", "source": "ABC-12", "status": "partial",
                "evidence": "only for images", "path": "/work/src/a.ts", "line": 4,
            }],
            "gaps": [finding("TODO left on the retry path", json!({ "path": "/work/src/b.ts", "line": 9 }))],
        }}),
    )
    .0;
    assert_eq!(parsed["claims"]["items"][0]["source"], "ABC-12");
    assert_eq!(parsed["claims"]["items"][0]["path"], "src/a.ts");
    assert_eq!(parsed["claims"]["gaps"][0]["path"], "src/b.ts");
}

#[test]
fn a_ledger_keeps_what_the_server_settled() {
    let seen = |text: &str| json!({ "behaviour": text, "path": "src/a.ts", "line": 4 });
    let claims = json!({
        "items": [{
            "claim": "Retries uploads", "source": "title", "status": "contradicted",
            "evidence": "e", "support": "unverified", "behaviours": [seen("Retries twice")],
        }],
        "gaps": [],
        "unclaimed": [seen("Deletes the draft")],
        "claimsNotMatched": 2,
        "blindNotes": ["n"],
    });
    let picked = limits_for(vec![ReportSection::Claims]);
    let (parsed, _) = parse_with(&picked, json!({ "claims": claims }));
    assert_eq!(parsed["claims"], claims);
}

// ---------------------------------------------------------------------------
// A section's answers put together
// ---------------------------------------------------------------------------

fn sev(title: &str, severity: &str) -> Value {
    json!({ "title": title, "detail": "d", "severity": severity, "path": "src/a.ts" })
}

fn all_limits() -> ReportLimits {
    ReportLimits {
        summary_words: 40,
        must_read_max: 5,
        changed_paths: ["src/a.ts".to_string()].into(),
        checkout_dir: None,
        sections: REPORT_SECTIONS.to_vec(),
    }
}

#[test]
fn keeps_a_checks_eight_most_severe_findings_across_groups_in_group_order_within_a_severity() {
    let combined = combine_section_answers(
        ReportSection::Tests,
        &[
            json!({ "status": "issues", "findings": [sev("a-low", "low"), sev("a-high", "high")] }),
            json!({ "status": "pass", "findings": [] }),
            json!({ "status": "issues", "findings": (["b1", "b2", "b3", "b4", "b5", "b6", "b7"].map(|t| sev(t, "medium"))) }),
        ],
        &[],
    );
    let mut expected = vec![sev("a-high", "high")];
    expected.extend(["b1", "b2", "b3", "b4", "b5", "b6", "b7"].map(|t| sev(t, "medium")));
    assert_eq!(
        combined,
        json!({ "tests": { "status": "issues", "findings": expected } })
    );
    assert_eq!(
        combine_section_answers(
            ReportSection::Tests,
            &[json!({ "status": "issues", "findings": [] })],
            &[]
        ),
        json!({ "tests": pass() })
    );
}

fn raw_risk(level: &str, concerns: Value) -> Value {
    json!({ "level": level, "clientImpact": "", "mitigations": [], "concerns": concerns, "changes": [] })
}

#[test]
fn keeps_a_lower_groups_high_concern_over_the_top_groups_medium_ones() {
    let mediums: Vec<Value> = ["m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8"]
        .map(|t| json!({ "title": t, "detail": "d", "severity": "medium" }))
        .into();
    let combined = combine_section_answers(
        ReportSection::Risk,
        &[
            raw_risk("high", Value::Array(mediums)),
            raw_risk(
                "low",
                json!([{ "title": "Mic stays live", "detail": "d", "severity": "high" }]),
            ),
        ],
        &[],
    );
    let picked = ReportLimits {
        sections: vec![ReportSection::Risk],
        ..all_limits()
    };
    let parsed = parse_with(&picked, combined).0;
    let concerns: Vec<&str> = parsed["risk"]["concerns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        concerns,
        ["Mic stays live", "m1", "m2", "m3", "m4", "m5", "m6", "m7"]
    );
}

#[test]
fn takes_risks_level_and_client_impact_from_its_highest_group_and_every_groups_changes() {
    let risk = |level: &str, n: u32| {
        json!({
            "level": level,
            "clientImpact": format!("impact {n}"),
            "mitigations": [format!("m{n}a"), format!("m{n}b")],
            "concerns": [{ "title": format!("c{n}"), "detail": "d" }],
            "changes": [{ "title": format!("change {n}"), "kind": "logic", "reach": "local", "evidence": "partial" }],
        })
    };
    let combined = combine_section_answers(
        ReportSection::Risk,
        &[risk("low", 1), risk("high", 2), risk("high", 3)],
        &[],
    );
    let risk = &combined["risk"];
    assert_eq!(risk["level"], "high");
    assert_eq!(risk["clientImpact"], "impact 2");
    assert_eq!(
        risk["mitigations"],
        json!(["m1a", "m1b", "m2a", "m2b", "m3a"])
    );
    assert_eq!(
        risk["concerns"],
        json!([
            { "title": "c2", "detail": "d" },
            { "title": "c1", "detail": "d" },
            { "title": "c3", "detail": "d" },
        ])
    );
    let changes: Vec<&str> = risk["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect();
    assert_eq!(changes, ["change 1", "change 2", "change 3"]);
}

#[test]
fn moves_a_whole_pr_sections_answer_into_place() {
    let summary = json!({ "summary": "s", "mustRead": [] });
    assert_eq!(
        combine_section_answers(ReportSection::Summary, std::slice::from_ref(&summary), &[]),
        summary
    );
    let flow = flow();
    assert_eq!(
        combine_section_answers(ReportSection::Flow, std::slice::from_ref(&flow), &[]),
        json!({ "flow": flow })
    );
}

#[test]
fn gives_each_group_of_a_grouped_section_a_fallback_its_schemas_take_and_none_to_a_whole_pr_run() {
    for section in REPORT_SECTIONS {
        let parts = section_parts(section, "", 2);
        if parts.len() == 1 {
            assert!(parts[0].fallback.is_none(), "{section:?}");
            continue;
        }
        let fallback = parts[1].fallback.clone().unwrap();
        check_section_answer(section, &fallback).unwrap();
        let combined =
            combine_section_answers(section, &[fallback.clone(), fallback], &[false, true]);
        let picked = ReportLimits {
            sections: vec![section],
            ..all_limits()
        };
        let report = parse_with(&picked, combined).0;
        assert!(
            Value::Object(report)
                .to_string()
                .contains("did not complete"),
            "{section:?}"
        );
    }
    assert!(
        section_parts(ReportSection::Tests, "", 0)[0]
            .fallback
            .is_none()
    );
}

#[test]
fn keeps_a_groups_did_not_complete_finding_however_many_findings_the_others_have() {
    let failed = section_parts(ReportSection::Bugs, "", 2)[1]
        .fallback
        .clone()
        .unwrap();
    let busy = json!({ "status": "issues", "findings": (["a", "b", "c", "d", "e", "f", "g", "h", "i"].map(|t| sev(t, "medium"))) });
    let combined = combine_section_answers(ReportSection::Bugs, &[busy, failed], &[false, true]);
    let got: Vec<&str> = combined["bugs"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        got,
        ["a", "b", "c", "d", "e", "f", "g", "Check did not complete"]
    );
}

#[test]
fn raises_risk_to_medium_for_a_group_that_fell_back_keeping_the_answered_groups_impact_and_changes()
{
    let failed = section_parts(ReportSection::Risk, "", 2)[1]
        .fallback
        .clone()
        .unwrap();
    let answered = json!({
        "level": "low",
        "clientImpact": "None.",
        "mitigations": ["m"],
        "concerns": (0..9).map(|i| json!({ "title": format!("c{i}"), "detail": "d" })).collect::<Vec<_>>(),
        "changes": [{ "title": "change", "kind": "logic", "reach": "local", "evidence": "partial" }],
    });
    let combined =
        combine_section_answers(ReportSection::Risk, &[answered, failed], &[false, true]);
    let risk = &combined["risk"];
    assert_eq!(risk["level"], "medium");
    assert_eq!(risk["clientImpact"], "None.");
    let concerns: Vec<&str> = risk["concerns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        concerns,
        [
            "c0",
            "c1",
            "c2",
            "c3",
            "c4",
            "c5",
            "c6",
            "Check did not complete"
        ]
    );
    assert_eq!(risk["changes"].as_array().unwrap().len(), 1);
}

#[test]
fn passes_a_single_groups_risk_through_and_takes_a_missing_list_of_changes_as_none() {
    let one = json!({ "level": "high", "clientImpact": "i", "mitigations": [], "concerns": [], "changes": null });
    let mut expected = one.clone();
    expected["changes"] = json!([]);
    assert_eq!(
        combine_section_answers(ReportSection::Risk, &[one], &[]),
        json!({ "risk": expected })
    );
}

#[test]
fn asks_an_approach_agent_again_when_it_answers_unrated() {
    let answer = json!({ "rating": "simpler", "reason": "r", "alternative": "a" });
    assert!(check_section_answer(ReportSection::Approach, &answer).is_ok());
    let mut unrated = answer;
    unrated["rating"] = "unrated".into();
    assert!(check_section_answer(ReportSection::Approach, &unrated).is_err());
}

#[test]
fn a_failed_repo_command_is_a_medium_finding_sorted_in_and_sets_issues() {
    use crate::features::review_workspaces::repo_commands::{CommandStatus, RepoCommandResult};
    let result = |status, exit_code| RepoCommandResult {
        argv: vec!["bun".into(), "test".into()],
        why: "tests".into(),
        status,
        exit_code,
        reason: None,
        output: String::new(),
    };
    let mut check = json!({
        "status": "issues",
        "findings": [{ "title": "low one", "severity": "low" }, { "title": "high one", "severity": "high" }],
    });
    let check = check.as_object_mut().unwrap();
    with_command_results(check, &[result(CommandStatus::Failed, Some(1))]);
    let titles: Vec<&str> = check["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["high one", "`bun test` failed", "low one"]);
    assert_eq!(check["findings"][1]["detail"], "It exited with code 1.");
    assert_eq!(check["commands"][0]["status"], "failed");

    let mut clean = json!({ "status": "pass", "findings": [] });
    let clean = clean.as_object_mut().unwrap();
    with_command_results(clean, &[result(CommandStatus::Passed, Some(0))]);
    assert_eq!(clean["status"], "pass");
    assert_eq!(clean["findings"], json!([]));

    for unrun in [CommandStatus::CouldntRun, CommandStatus::NotRun] {
        with_command_results(
            clean,
            &[
                result(CommandStatus::Passed, Some(0)),
                result(unrun, Some(127)),
            ],
        );
        assert_eq!(clean["status"], "incomplete", "{unrun:?}");
        assert_eq!(clean["findings"], json!([]));
    }
    assert_eq!(clean["commands"][1]["status"], "not-run");
}

#[test]
fn the_second_opinion_never_replaces_what_another_check_said() {
    let same = |detail: &str| {
        finding(
            "Migration locks the users table",
            json!({ "detail": detail, "path": "src/a.ts", "line": 4 }),
        )
    };
    let mut report = report_with(json!({
        "risk": risk_with(json!({ "concerns": [same("Every login waits.")] })),
        "improvements": { "status": "issues", "findings": [same("Batch it.")] },
        "secondOpinion": { "status": "issues", "findings": [same("Already handled, harmless.")] },
        "claims": { "items": [{
            "claim": "Migration locks the users table briefly", "source": "description",
            "status": "partial", "evidence": "e", "path": "src/a.ts", "line": 4,
        }], "gaps": [] },
    }))
    .as_object()
    .unwrap()
    .clone();
    let deduped = dedupe_findings(&report, &mut ReportAudit::default());
    assert_eq!(
        deduped["improvements"]["findings"][0]["detail"],
        "Batch it."
    );
    assert_eq!(titles(&deduped, "secondOpinion").len(), 1);
    assert!(deduped["claims"]["items"][0].get("coveredBy").is_none());

    // Without the improvement, the concern has nothing left to fold into.
    report.remove("improvements");
    let deduped = dedupe_findings(&report, &mut ReportAudit::default());
    let concern = &deduped["risk"]["concerns"][0];
    assert_eq!(concern["detail"], "Every login waits.");
    assert!(concern.get("alsoIn").is_none());
}

#[test]
fn a_kept_finding_may_be_a_security_problem_when_a_dropped_copy_may() {
    let copy = |security: Value| {
        finding(
            "Migration locks the users table",
            json!({ "path": "src/a.ts", "line": 4, "security": security }),
        )
    };
    let kept = |of_copy: Value| {
        let report = report_with(json!({
            "bugs": { "status": "issues", "findings": [copy(json!(false))] },
            "quality": { "status": "issues", "findings": [copy(of_copy)] },
        }));
        let deduped = dedupe_findings(report.as_object().unwrap(), &mut ReportAudit::default());
        assert!(titles(&deduped, "quality").is_empty());
        deduped["bugs"]["findings"][0]["security"].clone()
    };
    assert_eq!(kept(json!(true)), true);
    assert_eq!(kept(Value::Null), true);
    assert_eq!(kept(json!(false)), false);
}

#[test]
fn keeps_a_security_hole_as_a_finding_that_holds_the_pr_not_as_a_risk_concern() {
    let hole = || {
        at(
            "Email text reaches the agent prompt unfenced",
            10,
            "src/a.ts",
        )
    };
    let Value::Object(report) = report_with(json!({
        "security": issues(vec![hole()]),
        "risk": { "level": "low", "clientImpact": "", "mitigations": [], "concerns": [hole()] },
    })) else {
        unreachable!()
    };
    let deduped = cross_check(&report, &mut ReportAudit::default());
    assert_eq!(titles(&deduped, "security").len(), 1);
    assert_eq!(deduped["risk"]["concerns"], json!([]));
}

#[test]
fn keeps_one_copy_of_what_a_follow_up_pass_reports_again() {
    let finding = |title: &str, line: u32, severity: &str| json!({ "title": title, "detail": "d", "severity": severity, "path": "src/a.ts", "line": line });
    let first = json!({ "status": "issues", "findings": [
        finding("saveFeedback drops the second save", 10, "low"),
        finding("saveFeedback drops the second save", 11, "low"),
    ] });
    let again = json!({ "status": "issues", "findings": [
        finding("saveFeedback drops the second save", 12, "high"),
        finding("saveFeedback drops the second save", 90, "medium"),
    ] });
    let combined = combine_section_answers(ReportSection::Bugs, &[first, again], &[false, false]);
    let kept: Vec<_> = combined["bugs"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["line"].as_u64().unwrap(), f["severity"].as_str().unwrap()))
        .collect();
    // One pass's own findings both stay, and the more severe copy wins.
    assert_eq!(kept, [(12, "high"), (90, "medium"), (11, "low")]);

    // Whichever wins, it stays a possible security problem when one of them was.
    for (first, again) in [("low", "high"), ("high", "low")] {
        let copy = |severity: &str, security: Value| {
            let mut copy = finding("saveFeedback drops the second save", 10, severity);
            copy["security"] = security;
            json!({ "status": "issues", "findings": [copy] })
        };
        let security = |of: [Value; 2]| {
            let [a, b] = of;
            let answers = [copy(first, a), copy(again, b)];
            combine_section_answers(ReportSection::Bugs, &answers, &[false, false])["bugs"]
                ["findings"][0]["security"]
                .clone()
        };
        assert_eq!(security([json!(true), json!(false)]), true);
        assert_eq!(security([json!(false), json!(true)]), true);
        assert_ne!(security([Value::Null, json!(false)]), false);
        assert_eq!(security([json!(false), json!(false)]), false);
    }

    let risk = |title: &str| {
        json!({
            "level": "low", "clientImpact": "", "mitigations": [], "concerns": [],
            "changes": [{ "title": title, "kind": "logic", "path": "src/a.ts", "line": 10 }],
        })
    };
    let answers = [
        risk("Retry a failed charge once"),
        risk("Retry a failed charge once"),
    ];
    let combined = combine_section_answers(ReportSection::Risk, &answers, &[false, false]);
    assert_eq!(combined["risk"]["changes"].as_array().unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// Findings that cite no line
// ---------------------------------------------------------------------------

#[test]
fn asks_every_finding_gap_and_concern_for_its_place_quote_and_fix() {
    let required = |section, list: &str| -> Vec<String> {
        let schema = section_answer_schema(section, &limits());
        serde_json::from_value(schema["properties"][list]["items"]["required"].clone()).unwrap()
    };
    for (section, list) in [
        (ReportSection::Bugs, "findings"),
        (ReportSection::RepoVerify, "findings"),
        (ReportSection::PlaybookVerify, "findings"),
        (ReportSection::SecondOpinion, "findings"),
        (ReportSection::Claims, "gaps"),
        (ReportSection::Risk, "concerns"),
    ] {
        let required = required(section, list);
        for key in [
            "title", "detail", "fix", "path", "line", "quote", "security",
        ] {
            let times = required.iter().filter(|r| *r == key).count();
            assert_eq!(times, 1, "{section:?} {key}: {required:?}");
        }
    }
}

fn no_line(title: &str, severity: &str) -> Value {
    json!({ "title": title, "detail": "d", "severity": severity, "noLine": true })
}

/// Six findings that cite a line, then a high and a low one that don't.
fn crowded() -> Value {
    let mut findings: Vec<Value> = (1..=9).map(|n| sev(&format!("c{n}"), "medium")).collect();
    findings.insert(0, no_line("low, no line", "low"));
    findings.insert(0, no_line("high, no line", "high"));
    Value::Array(findings)
}

#[test]
fn ranks_findings_with_no_line_last_and_never_cuts_a_severe_security_or_malicious_one() {
    let kept = |section: ReportSection, key: &str, list: &str| -> Vec<String> {
        let mut answer = base_risk();
        answer["status"] = "issues".into();
        answer["items"] = json!([]);
        answer[list] = crowded();
        let combined = combine_section_answers(section, &[answer], &[false]);
        let picked = ReportLimits {
            sections: vec![section],
            ..all_limits()
        };
        parse_with(&picked, combined).0[key][list]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["title"].as_str().unwrap().to_string())
            .collect()
    };
    let severe = [
        "c1",
        "c2",
        "c3",
        "c4",
        "c5",
        "c6",
        "c7",
        "c8",
        "high, no line",
    ];
    assert_eq!(kept(ReportSection::Bugs, "bugs", "findings"), severe);
    assert_eq!(kept(ReportSection::Claims, "claims", "gaps"), severe);
    assert_eq!(kept(ReportSection::Risk, "risk", "concerns"), severe);
    let all = [
        "c1",
        "c2",
        "c3",
        "c4",
        "c5",
        "c6",
        "c7",
        "c8",
        "c9",
        "high, no line",
        "low, no line",
    ];
    assert_eq!(kept(ReportSection::Security, "security", "findings"), all);
    assert_eq!(kept(ReportSection::Malice, "malice", "findings"), all);
}

#[test]
fn never_cuts_a_high_finding_for_room() {
    let findings: Vec<Value> = (1..=7).map(|n| sev(&format!("h{n}"), "high")).collect();
    let combined = combine_section_answers(ReportSection::Bugs, &[issues(findings)], &[false]);
    let picked = limits_for(vec![ReportSection::Bugs]);
    let parsed = parse_with(&picked, combined).0;
    assert_eq!(titles(&parsed, "bugs").len(), 7);
}

#[test]
fn keeps_the_quote_fix_and_mark_and_leaves_them_off_a_finding_without_them() {
    let cited = json!({
        "title": "t", "detail": "d", "severity": "high", "fix": "Await it.",
        "path": "src/a.ts", "line": 3, "quote": "save();",
    });
    let parsed = parse(report_with(json!({
        "bugs": issues(vec![cited.clone(), no_line("n", "high")]),
        "tests": issues(vec![finding("old", json!({}))]),
    })));
    assert_eq!(parsed["bugs"]["findings"][0], cited);
    assert_eq!(parsed["bugs"]["findings"][1], no_line("n", "high"));
    assert_eq!(parsed["tests"]["findings"][0], finding("old", json!({})));
}

#[test]
fn reads_a_severe_finding_listed_past_the_cap() {
    let mut findings: Vec<Value> = (1..=MAX_FINDINGS)
        .map(|n| sev(&format!("low {n}"), "low"))
        .collect();
    findings.push(sev("late", "high"));
    let parsed = parse(report_with(json!({ "bugs": issues(findings) })));
    assert_eq!(titles(&parsed, "bugs")[0], "late");
    assert_eq!(titles(&parsed, "bugs").len(), MAX_FINDINGS);
}

#[test]
fn a_problem_several_checks_found_stays_under_security_then_rollout_then_external_services() {
    let same = || {
        issues(vec![finding(
            "Drops a column still read",
            json!({ "path": "src/a.ts", "line": 3 }),
        )])
    };
    let parsed = parse(report_with(
        json!({ "security": same(), "rollout": same(), "externalServices": same(), "bugs": same() }),
    ));
    assert_eq!(
        parsed["security"]["findings"][0]["alsoIn"],
        json!(["rollout", "externalServices", "bugs"])
    );
    assert!(titles(&parsed, "rollout").is_empty());

    let parsed = parse(report_with(json!({ "rollout": same(), "bugs": same() })));
    assert_eq!(parsed["rollout"]["findings"][0]["alsoIn"], json!(["bugs"]));
    assert!(titles(&parsed, "bugs").is_empty());

    let parsed = parse(report_with(
        json!({ "externalServices": same(), "bugs": same() }),
    ));
    let kept = &parsed["externalServices"]["findings"][0];
    assert_eq!(kept["alsoIn"], json!(["bugs"]));
    assert!(titles(&parsed, "bugs").is_empty());
}

#[test]
fn keeps_only_a_must_reads_first_question() {
    let reason = |text: &str| {
        parse(report_with(
            json!({ "mustRead": [{ "path": "src/a.ts", "reason": text }] }),
        ))["mustRead"][0]["reason"]
            .clone()
    };
    assert_eq!(
        reason("Does a retry bill twice? Is the key reused?"),
        "Does a retry bill twice?"
    );
    // Not the end of a question.
    assert_eq!(
        reason("Is `user?.id` set before `save`?"),
        "Is `user?.id` set before `save`?"
    );
    assert_eq!(
        reason("Does `ok ? a : b` pick b on a timeout? Always?"),
        "Does `ok ? a : b` pick b on a timeout?"
    );
    assert_eq!(reason("The core of the change."), "The core of the change.");
}
