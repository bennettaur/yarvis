//! Review triage, a trial of the decision model on verification reports. Once
//! a malicious-intent check has finished, the model is asked about each
//! tripwire the check was given, and its answer is stored beside what the
//! check decided. Nothing here changes a report.

use std::path::Path;

use futures_util::StreamExt;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use uuid::Uuid;
use yarvis_llm::decision::{DecisionMode, TrialMode};
use yarvis_llm::error::redact_secrets;

use super::agent_context::{clip, unfenced_patch};
use super::patch_files::PatchIndexEntry;
use super::tripwires::{Tripwire, TripwireKind, has_assertion, has_hidden_text};
use super::verification::report::{CHECK_FAILED_TITLE, UNREAD_KEY};
use crate::AppState;
use crate::features::agents::decide::{Judged, decision_model_config, judge};
use crate::features::agents::decision_records::{
    NewRecord, RecordedDecision, ReportItem, insert_record,
};

/// The most questions one run asks. The list is most telling first.
const MAX_QUESTIONS: usize = 20;
const AT_ONCE: usize = 2;
/// Across every run, so several reports finishing together don't hold up the
/// decision model's other uses.
static ASKING: Semaphore = Semaphore::const_new(AT_ONCE);

/// Leaves room in a decision's input for the line about the tripwire.
const MAX_EXCERPT_CHARS: usize = 4_500;
const MAX_TARGET_LINE_CHARS: usize = 1_500;
const MAX_LINE_CHARS: usize = 300;
const MAX_PATH_CHARS: usize = 300;
const MAX_SUBJECT_CHARS: usize = 300;
/// Invisible characters in a row past this many are counted, not written out.
const MAX_HIDDEN_RUN: usize = 8;

const NOT_SHOWN: &str = "[more of the patch is not shown]";

/// One malicious-intent check whose tripwires are asked about when it ends.
pub struct TriageRun {
    pub state: AppState,
    pub run_id: Uuid,
    pub ref_key: String,
    pub head_sha: String,
    pub index: Vec<PatchIndexEntry>,
}

struct Question {
    path: String,
    subject: String,
    outcome: Option<&'static str>,
    input: String,
}

impl TriageRun {
    /// Asks about the tripwires in a finished check's `report`. The patches
    /// are read from `context`, which goes before the first question is asked.
    pub async fn after_check(self, report: Value, context: TempDir) {
        let config = decision_model_config(&self.state).await;
        if config.review_triage != TrialMode::Trial || config.model.is_none() {
            return;
        }
        let questions = self.questions(&report, context.path()).await;
        drop(context);
        let name = RecordedDecision::ReportTripwire.as_str();
        let (state, config) = (&self.state, &config);
        let mut answers = futures_util::stream::iter(questions)
            .map(|question| async move {
                let _permit = ASKING.acquire().await;
                let judged = judge(state, config, name, &question.input, None).await;
                (question, judged)
            })
            .buffered(AT_ONCE);
        while let Some((question, judged)) = answers.next().await {
            // No usable model, or the specialist is switched off.
            let Some(judged) = judged else { return };
            if let Err(e) = self.record(&question, &judged).await {
                tracing::warn!("[review-triage] could not record an answer: {e}");
            }
        }
    }

    async fn questions(&self, report: &Value, context_dir: &Path) -> Vec<Question> {
        let tripwires: Vec<Tripwire> =
            serde_json::from_value(report["malice"]["tripwires"].clone()).unwrap_or_default();
        if tripwires.len() > MAX_QUESTIONS {
            tracing::info!(
                "[review-triage] run {}: asking about {MAX_QUESTIONS} of {} tripwires",
                self.run_id,
                tripwires.len()
            );
        }
        let mut questions = Vec::new();
        for tripwire in tripwires.iter().take(MAX_QUESTIONS) {
            let Some(entry) = self.index.iter().find(|e| e.path == tripwire.path) else {
                continue;
            };
            let written = match &entry.patch_file {
                Some(file) => tokio::fs::read_to_string(context_dir.join(file)).await.ok(),
                None => None,
            };
            let patch = match written.as_deref().and_then(|w| unfenced_patch(w, "diff")) {
                Some(text) => ShownPatch::Text {
                    text,
                    cut_off: entry.truncated,
                },
                None => ShownPatch::Missing(entry.no_patch.as_deref().unwrap_or("not available")),
            };
            let Some(input) = question_input(tripwire, &entry.status, patch) else {
                continue;
            };
            questions.push(Question {
                path: tripwire.path.clone(),
                subject: subject(tripwire),
                outcome: outcome(report, &tripwire.path),
                input,
            });
        }
        questions
    }

    async fn record(&self, question: &Question, judged: &Judged) -> Result<(), String> {
        let pool = self.state.db.pool().map_err(|e| e.to_string())?;
        let mut db = pool.acquire().await.map_err(|e| e.to_string())?;
        let mut record = NewRecord::new(
            RecordedDecision::ReportTripwire,
            DecisionMode::Trial,
            judged,
        );
        record.report_item = Some(ReportItem {
            run_id: self.run_id,
            ref_key: &self.ref_key,
            head_sha: &self.head_sha,
            path: &question.path,
            subject: &question.subject,
            outcome: question.outcome,
            input: &question.input,
        });
        insert_record(&mut db, record)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// What the check decided about the file a tripwire is in, since a finding
/// names a file rather than a tripwire. `None` when the check may not have
/// read the file.
fn outcome(report: &Value, path: &str) -> Option<&'static str> {
    let findings = report["malice"]["findings"].as_array();
    let findings = findings.map(Vec::as_slice).unwrap_or_default();
    let failed = |f: &Value| f["title"] == CHECK_FAILED_TITLE;
    if findings.iter().any(|f| !failed(f) && f["path"] == path) {
        return Some("reported");
    }
    let unread = report[UNREAD_KEY]
        .as_array()
        .is_some_and(|paths| paths.iter().any(|p| p == path));
    (!unread && !findings.iter().any(failed)).then_some("not-reported")
}

fn subject(tripwire: &Tripwire) -> String {
    let line = tripwire.line.map(|l| format!(":{l}")).unwrap_or_default();
    let text = format!("{}{line}: {}", tripwire.path, tripwire.note);
    clip(&shown(&text, usize::MAX), MAX_SUBJECT_CHARS)
}

/// What the model can be shown of a file's patch.
pub(super) enum ShownPatch<'a> {
    /// A patch numbered by `number_patch`.
    Text { text: &'a str, cut_off: bool },
    /// Why there is none.
    Missing(&'a str),
}

/// The text the model is given about one tripwire: what set it off, then the
/// patch around it. `None` when the line it is on isn't in the patch.
pub(super) fn question_input(
    tripwire: &Tripwire,
    status: &str,
    patch: ShownPatch<'_>,
) -> Option<String> {
    let about = json!({
        "rule": tripwire.kind,
        "note": shown(&tripwire.note, MAX_PATH_CHARS),
        "file": shown(&tripwire.path, MAX_PATH_CHARS),
        "line": tripwire.line,
        "status": status,
    });
    let patch = match patch {
        ShownPatch::Text { text, cut_off } => {
            format!("Patch:\n{}", excerpt(tripwire, text, cut_off)?)
        }
        ShownPatch::Missing(why) => format!("No patch to show: {why}."),
    };
    Some(format!("{about}\n\n{patch}"))
}

/// The part of a numbered patch around what a tripwire marked.
fn excerpt(tripwire: &Tripwire, patch: &str, cut_off: bool) -> Option<String> {
    let lines: Vec<&str> = patch.lines().collect();
    let target = target_line(tripwire, &lines)?;
    let mut kept = vec![shown(lines[target], MAX_TARGET_LINE_CHARS)];
    let mut left = MAX_EXCERPT_CHARS.saturating_sub(kept[0].chars().count());
    let (mut first, mut last) = (target, target);
    let (mut before_fits, mut after_fits) = (true, true);
    while before_fits || after_fits {
        after_fits = after_fits && last + 1 < lines.len();
        if after_fits {
            let line = shown(lines[last + 1], MAX_LINE_CHARS);
            let size = line.chars().count() + 1;
            after_fits = size <= left;
            if after_fits {
                left -= size;
                last += 1;
                kept.push(line);
            }
        }
        before_fits = before_fits && first > 0;
        if before_fits {
            let line = shown(lines[first - 1], MAX_LINE_CHARS);
            let size = line.chars().count() + 1;
            before_fits = size <= left;
            if before_fits {
                left -= size;
                first -= 1;
                kept.insert(0, line);
            }
        }
    }
    if first > 0 {
        kept.insert(0, NOT_SHOWN.into());
    }
    if last + 1 < lines.len() || cut_off {
        kept.push(NOT_SHOWN.into());
    }
    Some(kept.join("\n"))
}

/// Where the excerpt is centred: the tripwire's own line, or for one about the
/// whole file, the first line that says the most about it.
fn target_line(tripwire: &Tripwire, lines: &[&str]) -> Option<usize> {
    let first = |wanted: &dyn Fn(&str) -> bool| lines.iter().position(|l| wanted(l));
    if let Some(line) = tripwire.line {
        let line = line.to_string();
        return first(&|l| numbered(l, '+') == Some(&line));
    }
    let removed = |l: &str| numbered(l, '-').is_some();
    let changed = |l: &str| removed(l) || numbered(l, '+').is_some();
    let lost = if tripwire.kind == TripwireKind::TestTampering {
        first(&|l| removed(l) && has_assertion(l)).or_else(|| first(&removed))
    } else {
        None
    };
    lost.or_else(|| first(&changed))
        .or((!lines.is_empty()).then_some(0))
}

/// The line number `number_patch` gave a line with this mark, or `None` for
/// any other line, such as a `+++` header.
fn numbered(line: &str, mark: char) -> Option<&str> {
    let number = line.strip_prefix(mark)?.trim_start_matches(' ');
    let number = number.split_once("  ")?.0;
    let digits = number.strip_prefix('b').unwrap_or(number);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(number)
}

/// Text as the model and Settings see it: secrets out, invisible characters
/// written as codes, and cut to `max` characters.
fn shown(text: &str, max: usize) -> String {
    let redacted = redact_secrets(text);
    let mut out = String::with_capacity(redacted.len());
    let mut first_hidden = None;
    let mut run = 0;
    for c in redacted.chars().chain(std::iter::once(' ')) {
        if has_hidden_text(c.encode_utf8(&mut [0; 4])) {
            first_hidden.get_or_insert_with(|| out.chars().count());
            run += 1;
            if run <= MAX_HIDDEN_RUN {
                out.extend(c.escape_unicode());
            }
            continue;
        }
        if run > MAX_HIDDEN_RUN {
            out.push_str(&format!("[{} more invisible]", run - MAX_HIDDEN_RUN));
        }
        run = 0;
        out.push(c);
    }
    out.pop();
    cut_line(&out, max, first_hidden)
}

/// Cuts the middle out of a long line, or, when it holds an invisible
/// character, keeps the part around the first one.
fn cut_line(line: &str, max: usize, first_hidden: Option<usize>) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= max {
        return line.to_string();
    }
    let cut = |n: usize| format!("[{n} characters cut]");
    // Room for the notes themselves.
    let room = max.saturating_sub(2 * cut(chars.len()).len());
    let text = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    match first_hidden {
        Some(at) if at + room / 3 > room => {
            let from = at - room / 3;
            let to = (from + room).min(chars.len());
            let mut out = format!("{}{}", cut(from), text(from, to));
            if to < chars.len() {
                out.push_str(&cut(chars.len() - to));
            }
            out
        }
        _ => {
            let tail = room / 3;
            let head = room - tail;
            format!(
                "{}{}{}",
                text(0, head),
                cut(chars.len() - room),
                text(chars.len() - tail, chars.len())
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::agent_context::number_patch;
    use super::*;

    fn tripwire(kind: TripwireKind, line: Option<u64>) -> Tripwire {
        Tripwire {
            kind,
            path: "src/a.ts".into(),
            line,
            note: "a note".into(),
        }
    }

    fn input(tripwire: &Tripwire, patch: &str) -> Option<String> {
        let text = &number_patch(patch);
        let patch = ShownPatch::Text {
            text,
            cut_off: false,
        };
        question_input(tripwire, "modified", patch)
    }

    #[test]
    fn gives_the_rule_the_file_and_the_whole_of_a_short_patch() {
        let text = input(
            &tripwire(TripwireKind::OpaqueBlob, Some(2)),
            "@@ -1 +1,2 @@\n ctx\n+new",
        )
        .unwrap();
        let (about, patch) = text.split_once("\n\n").unwrap();
        let about: Value = serde_json::from_str(about).unwrap();
        assert_eq!(
            about,
            json!({ "rule": "opaque-blob", "note": "a note", "file": "src/a.ts", "line": 2, "status": "modified" })
        );
        assert_eq!(patch, "Patch:\n@@ -1 +1,2 @@\n      1  ctx\n+     2  new");
    }

    #[test]
    fn keeps_the_marked_line_of_a_long_patch_and_says_what_is_left_out() {
        let added: Vec<String> = (1..=2000).map(|n| format!("+line number {n}")).collect();
        let patch = format!("@@ -0,0 +1,2000 @@\n{}", added.join("\n"));
        let text = input(&tripwire(TripwireKind::OpaqueBlob, Some(1000)), &patch).unwrap();
        assert!(text.contains("line number 1000\n"));
        assert!(!text.contains("line number 1\n") && !text.contains("line number 2000"));
        assert_eq!(text.matches(NOT_SHOWN).count(), 2);
        assert!(text.chars().count() < 6_000);
    }

    #[test]
    fn asks_nothing_about_a_line_the_cut_off_patch_does_not_reach() {
        let wire = tripwire(TripwireKind::OpaqueBlob, Some(9));
        assert_eq!(input(&wire, "@@ -1 +1,2 @@\n ctx\n+new"), None);
    }

    #[test]
    fn centres_a_gutted_test_on_the_assertion_it_lost() {
        let added: Vec<String> = (1..=900).map(|n| format!("+filler {n}")).collect();
        let patch = format!(
            "@@ -1,2 +1,900 @@\n-import x\n{}\n-  expect(status).toBe(403);",
            added.join("\n")
        );
        let text = input(&tripwire(TripwireKind::TestTampering, None), &patch).unwrap();
        assert!(text.contains("expect(status)"));
    }

    #[test]
    fn says_why_there_is_no_patch() {
        let wire = tripwire(TripwireKind::Binary, None);
        let text = question_input(&wire, "added", ShownPatch::Missing("binary")).unwrap();
        assert!(text.ends_with("\n\nNo patch to show: binary."));
    }

    #[test]
    fn writes_invisible_characters_as_codes_and_takes_secrets_out() {
        let key = format!("ghp_{}", "a1B2".repeat(9));
        let text = shown(&format!("role\u{202e} {key}"), 300);
        assert_eq!(text, "role\\u{202e} [redacted-token]");
        let run = shown(&format!("a{}b", "\u{fe01}".repeat(500)), 300);
        assert!(run.ends_with("[492 more invisible]b"), "{run}");
    }

    #[test]
    fn cuts_a_long_line_but_keeps_its_end_and_any_invisible_character() {
        let long = shown(&format!("start{}end", "-".repeat(5_000)), 300);
        assert!(long.starts_with("start") && long.ends_with("end"));
        assert!(long.chars().count() <= 300 && long.contains("characters cut"));
        let hidden = format!("{}\u{202e}{}", "a ".repeat(2_000), "b ".repeat(2_000));
        let hidden = shown(&hidden, 300);
        assert!(hidden.contains("\\u{202e}") && hidden.chars().count() <= 300);
    }

    #[test]
    fn the_outcome_is_whether_the_check_reported_the_file() {
        let report = |findings: Value, unread: Value| json!({ "malice": { "findings": findings }, UNREAD_KEY: unread });
        let named = report(json!([{ "title": "t", "path": "a" }]), json!(["a"]));
        assert_eq!(outcome(&named, "a"), Some("reported"));
        assert_eq!(outcome(&named, "b"), Some("not-reported"));
        let unread = report(json!([]), json!(["a"]));
        assert_eq!(outcome(&unread, "a"), None);
        let failed = report(json!([{ "title": CHECK_FAILED_TITLE }]), json!([]));
        assert_eq!(outcome(&failed, "a"), None);
    }
}
