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
use yarvis_llm::decision::{DecisionMode, DecisionModelConfig, TrialMode};
use yarvis_llm::error::{LineRedactor, redact_secrets};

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
        // Redacting a big patch is slow, so not on a thread requests share.
        let read = tokio::task::spawn_blocking(move || {
            let questions = self.questions(&report, context.path());
            (self, questions)
        });
        let Ok((run, questions)) = read.await else {
            tracing::warn!("[review-triage] could not read the patches");
            return;
        };
        let (state, config) = (&run.state, &config);
        let mut answers = futures_util::stream::iter(questions)
            .map(|question| async move {
                let _permit = ASKING.acquire().await;
                let judged = ask(state, config, &question.input).await;
                (question, judged)
            })
            .buffered(AT_ONCE);
        while let Some((question, judged)) = answers.next().await {
            // No usable model, the specialist is switched off, or the
            // setting has changed.
            let Some(judged) = judged else { return };
            if let Err(e) = run.record(&question, &judged).await {
                tracing::warn!("[review-triage] could not record an answer: {e}");
            }
        }
    }

    fn questions(&self, report: &Value, context_dir: &Path) -> Vec<Question> {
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
            let file = entry.patch_file.as_ref();
            let written = file.and_then(|f| std::fs::read_to_string(context_dir.join(f)).ok());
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
                outcome: outcome(report, entry),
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

/// Asks one question, unless the trial has been switched off or given another
/// model since `config` was read.
async fn ask(state: &AppState, config: &DecisionModelConfig, input: &str) -> Option<Judged> {
    let now = decision_model_config(state).await;
    if now.review_triage != TrialMode::Trial || now.model != config.model {
        return None;
    }
    let name = RecordedDecision::ReportTripwire.as_str();
    judge(state, config, name, input, None).await
}

/// What the check decided about the file a tripwire is in, since a finding
/// names a file rather than a tripwire. `None` when the check may not have
/// read all of the file, or when a finding doesn't say which file it is in.
fn outcome(report: &Value, entry: &PatchIndexEntry) -> Option<&'static str> {
    let path = entry.path.as_str();
    let findings = report["malice"]["findings"].as_array();
    let findings = findings.map(Vec::as_slice).unwrap_or_default();
    let failed = |f: &Value| f["title"] == CHECK_FAILED_TITLE;
    if findings.iter().any(|f| !failed(f) && f["path"] == path) {
        return Some("reported");
    }
    let read_in_full = entry.patch_file.is_some() && entry.skim.is_none() && !entry.truncated;
    let unread = report[UNREAD_KEY]
        .as_array()
        .is_some_and(|paths| paths.iter().any(|p| p == path));
    let unsure = findings.iter().any(|f| failed(f) || !f["path"].is_string());
    (read_in_full && !unread && !unsure).then_some("not-reported")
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
    // Every line in order, since only a private key's first line says it is one.
    let mut redactor = LineRedactor::default();
    let lines: Vec<String> = lines
        .iter()
        .map(|line| {
            let (gutter, text) = split_gutter(line);
            format!("{gutter}{}", redactor.redact(text))
        })
        .collect();
    let mut kept = vec![visible(&lines[target], MAX_TARGET_LINE_CHARS)];
    let mut left = MAX_EXCERPT_CHARS.saturating_sub(kept[0].chars().count());
    let (mut first, mut last) = (target, target);
    let (mut before_fits, mut after_fits) = (true, true);
    while before_fits || after_fits {
        after_fits = after_fits && last + 1 < lines.len();
        if after_fits {
            let line = visible(&lines[last + 1], MAX_LINE_CHARS);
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
            let line = visible(&lines[first - 1], MAX_LINE_CHARS);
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

/// A patch line's mark and number, and the file's own text after them.
fn split_gutter(line: &str) -> (&str, &str) {
    let number = ['+', '-', ' '].iter().find_map(|m| numbered(line, *m));
    let text = number.and_then(|n| line.split_once(&format!("{n}  ")));
    let text = text.map_or(line, |(_, text)| text);
    line.split_at(line.len() - text.len())
}

/// Text as the model and Settings see it: secrets out, then [`visible`].
fn shown(text: &str, max: usize) -> String {
    visible(&redact_secrets(text), max)
}

/// Invisible characters written as codes, and cut to `max` characters.
fn visible(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut first_hidden = None;
    let mut run = 0;
    for c in text.chars().chain(std::iter::once(' ')) {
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

    /// The `n`th full line of a made-up private key's body.
    fn key_line(n: usize) -> String {
        format!("{n:04}{}", "aB3/".repeat(15))
    }

    fn key_patch(body_lines: usize) -> String {
        let body: Vec<String> = (0..body_lines)
            .map(|n| format!("+{}", key_line(n)))
            .collect();
        format!(
            "@@ -0,0 +1,{} @@\n+-----BEGIN PRIVATE KEY-----\n{}\n+c2hvcnRsYXN0\n+-----END PRIVATE KEY-----\n+after the key",
            body_lines + 4,
            body.join("\n")
        )
    }

    #[test]
    fn takes_every_line_of_a_private_key_out() {
        let wire = tripwire(TripwireKind::OpaqueBlob, Some(3));
        let text = input(&wire, &key_patch(5)).unwrap();
        assert!(
            !text.contains("aB3/") && !text.contains("c2hvcnRsYXN0"),
            "{text}"
        );
        assert!(text.contains("+     3  [redacted-token]\n"), "{text}");
        assert!(text.ends_with("+     9  after the key"), "{text}");
    }

    #[test]
    fn takes_a_private_key_out_when_its_first_line_is_not_in_the_excerpt() {
        // Redacted lines are short, so long ones around the key fill the excerpt.
        let filler = format!("+{}\n", "x y ".repeat(75)).repeat(20);
        let patch = format!(
            "@@ -0,0 +1,140 @@\n+-----BEGIN PRIVATE KEY-----\n{filler}+{}\n{filler}",
            key_line(1)
        );
        let wire = tripwire(TripwireKind::OpaqueBlob, Some(22));
        let text = input(&wire, &patch).unwrap();
        assert!(text.contains(&format!("{NOT_SHOWN}\n+")), "{text}");
        assert!(!text.contains("aB3/"), "{text}");
        assert!(text.contains("+    22  [redacted-token]\n"), "{text}");
    }

    #[test]
    fn splits_the_gutter_from_the_files_own_text() {
        let patch = number_patch("@@ -1,2 +1,2 @@\n ctx\n-1  old\n+2  new\n+");
        let split: Vec<_> = patch.lines().map(split_gutter).collect();
        assert_eq!(
            split,
            [
                ("", "@@ -1,2 +1,2 @@"),
                ("      1  ", "ctx"),
                ("-    b2  ", "1  old"),
                ("+     2  ", "2  new"),
                ("+     3  ", ""),
            ]
        );
    }

    fn entry(path: &str) -> PatchIndexEntry {
        PatchIndexEntry {
            path: path.into(),
            old_path: None,
            status: "modified".into(),
            additions: 1,
            deletions: 0,
            binary: false,
            patch_file: Some(format!("patches/{path}.diff")),
            lines: 1,
            bytes: 1,
            truncated: false,
            no_patch: None,
            hunks: Vec::new(),
            skim: None,
            marked_by_pr: false,
            long_lines: 0,
        }
    }

    #[test]
    fn the_outcome_is_whether_the_check_reported_the_file() {
        let report = |findings: Value, unread: Value| json!({ "malice": { "findings": findings }, UNREAD_KEY: unread });
        let named = report(json!([{ "title": "t", "path": "a" }]), json!(["a"]));
        assert_eq!(outcome(&named, &entry("a")), Some("reported"));
        assert_eq!(outcome(&named, &entry("b")), Some("not-reported"));
        let unread = report(json!([]), json!(["a"]));
        assert_eq!(outcome(&unread, &entry("a")), None);
        let failed = report(json!([{ "title": CHECK_FAILED_TITLE }]), json!([]));
        assert_eq!(outcome(&failed, &entry("a")), None);
    }

    #[test]
    fn a_finding_with_no_file_leaves_the_other_files_undecided() {
        let findings = json!([{ "title": "t", "path": "a" }, { "title": "u", "noLine": true }]);
        let report = json!({ "malice": { "findings": findings }, UNREAD_KEY: [] });
        assert_eq!(outcome(&report, &entry("a")), Some("reported"));
        assert_eq!(outcome(&report, &entry("b")), None);
    }

    #[test]
    fn a_file_the_check_was_not_made_to_read_has_an_outcome_only_when_reported() {
        let skimmed = PatchIndexEntry {
            skim: Some("lockfile".into()),
            ..entry("a")
        };
        let without_patch = PatchIndexEntry {
            patch_file: None,
            ..entry("a")
        };
        let cut_off = PatchIndexEntry {
            truncated: true,
            ..entry("a")
        };
        let quiet = json!({ "malice": { "findings": [] }, UNREAD_KEY: [] });
        let named = json!({ "malice": { "findings": [{ "title": "t", "path": "a" }] } });
        for entry in [skimmed, without_patch, cut_off] {
            assert_eq!(outcome(&quiet, &entry), None);
            assert_eq!(outcome(&named, &entry), Some("reported"));
        }
    }
}
