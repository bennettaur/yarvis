//! Stands in for the verification agents in tests: each process of a
//! section's run is told which agent it runs as (`--agent`), so a fake
//! `claude` answers with that agent's part of a whole report. Test-only.

use std::fs;
use std::io;
use std::path::Path;

use serde_json::{Value, json};

use super::verification::{REPORT_SECTIONS, ReportSection};

/// The report's key for a section.
fn section_key(section: ReportSection) -> String {
    match serde_json::to_value(section) {
        Ok(Value::String(key)) => key,
        _ => unreachable!("a report section serializes as a string"),
    }
}

/// What a later reading group answers, so a report's findings appear once.
fn later_group(name: &str) -> Value {
    match name {
        "risk-reviewer" => json!({
            "level": "low", "clientImpact": "", "mitigations": [], "concerns": []
        }),
        "behaviour-reader" => json!({ "behaviours": [] }),
        _ => json!({ "status": "pass", "findings": [] }),
    }
}

/// The claim ledger's three agents' answers, the matcher's last, that come to
/// the report's `claims`.
fn ledger_answers(claims: &Value) -> [(&'static str, Value); 3] {
    let none = json!([]);
    let items = claims["items"].as_array().cloned().unwrap_or_default();
    let matched: Vec<Value> = items
        .iter()
        .zip(1..)
        .map(|(item, i)| {
            let mut matched = json!({ "id": format!("C{i}") });
            for (key, value) in item.as_object().into_iter().flatten() {
                matched[key] = value.clone();
            }
            matched
        })
        .collect();
    [
        ("claims-lister", json!({ "claims": items })),
        (
            "behaviour-reader",
            json!({ "behaviours": claims.get("unclaimed").unwrap_or(&none) }),
        ),
        (
            "claims-verifier",
            json!({ "claims": matched, "gaps": claims.get("gaps").unwrap_or(&none) }),
        ),
    ]
}

/// A Claude Code stream-json result line carrying `answer` as its structured
/// output.
fn result_line(answer: &Value) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": "done",
        "total_cost_usd": 0.01,
        "duration_ms": 1000,
        "session_id": "session-1",
        "structured_output": answer,
    })
}

fn agent_name(agent: &str) -> &str {
    agent.strip_prefix("yarvis-review:").unwrap_or(agent)
}

/// Writes, under `dir/answers`, each section's answer from `report` as its
/// agent would give it: the summary agent's `summary` and `mustRead`, every
/// other agent its own field. Group 1 (or the only process) answers that; a
/// later group of a grouped section answers a pass.
pub fn write_agent_answers(dir: &Path, report: &Value) -> io::Result<()> {
    let answers = dir.join("answers");
    fs::create_dir_all(&answers)?;
    let write = |name: String, answer: &Value| {
        fs::write(answers.join(name), format!("{}\n", result_line(answer)))
    };
    for section in REPORT_SECTIONS {
        let answer = if section == ReportSection::Summary {
            report.get("summary").map(|summary| {
                json!({
                    "summary": summary,
                    "mustRead": report.get("mustRead").cloned().unwrap_or(json!([])),
                })
            })
        } else {
            report.get(section_key(section)).cloned()
        };
        let Some(answer) = answer else { continue };
        if section == ReportSection::Claims {
            for (name, answer) in ledger_answers(&answer) {
                write(format!("{name}.jsonl"), &answer)?;
                write(format!("{name}.later.jsonl"), &later_group(name))?;
            }
            continue;
        }
        let name = agent_name(section.agent());
        write(format!("{name}.jsonl"), &answer)?;
        write(format!("{name}.later.jsonl"), &later_group(name))?;
    }
    Ok(())
}

/// Shell for a fake `claude` that prints the answer [`write_agent_answers`]
/// wrote for the agent named by `--agent`. It expects the prompt in `$input`.
pub fn print_agent_answer(dir: &Path) -> String {
    let dir = dir.display();
    format!(
        r#"agent=""; prev=""
for a in "$@"; do [ "$prev" = "--agent" ] && agent="$a"; prev="$a"; done
name="${{agent#yarvis-review:}}"
case "$input" in
  *"GROUP=1") cat "{dir}/answers/$name.jsonl" ;;
  *"GROUP="*) cat "{dir}/answers/$name.later.jsonl" ;;
  *) cat "{dir}/answers/$name.jsonl" ;;
esac"#
    )
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn answer_for(dir: &Path, agent: &str, input: &str) -> Value {
        let out = Command::new("sh")
            .args(["-c", &print_agent_answer(dir), "claude", "--agent", agent])
            .env("input", input)
            .output()
            .unwrap();
        let line: Value = serde_json::from_slice(&out.stdout).unwrap();
        line["structured_output"].clone()
    }

    #[test]
    fn answers_each_agent_its_own_section_and_later_groups_a_pass() {
        let dir = tempfile::tempdir().unwrap();
        let bugs = json!({ "status": "issues", "findings": [{ "title": "x" }] });
        write_agent_answers(
            dir.path(),
            &json!({ "summary": "s", "mustRead": ["a.ts"], "bugs": bugs, "repoVerify": { "status": "pass" } }),
        )
        .unwrap();
        assert_eq!(
            answer_for(dir.path(), "yarvis-review:change-summary", "task"),
            json!({ "summary": "s", "mustRead": ["a.ts"] })
        );
        assert_eq!(
            answer_for(dir.path(), "yarvis-review:bug-hunter", "...GROUP=1"),
            bugs
        );
        assert_eq!(
            answer_for(dir.path(), "yarvis-review:bug-hunter", "...GROUP=2"),
            json!({ "status": "pass", "findings": [] })
        );
        assert!(dir.path().join("answers/repo-verifier.jsonl").exists());
        // A section the report leaves out gets no answer file.
        assert!(!dir.path().join("answers/risk-reviewer.jsonl").exists());
    }

    #[test]
    fn names_every_section_by_its_report_key() {
        assert_eq!(section_key(ReportSection::RepoVerify), "repoVerify");
        assert_eq!(section_key(ReportSection::ChangeMap), "changeMap");
    }
}
