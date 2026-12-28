//! The output of a pull request's failed GitHub Actions jobs, read through
//! the API with the user's token. Workspace agents can't reach the host
//! GitHub keeps logs on from their sandbox, and the PR page shouldn't send
//! the user to GitHub to see why a check failed, so the server fetches the
//! log, cuts it down to the failing step's last lines and redacts it.

use chrono::{DateTime, Duration, FixedOffset};
use futures_util::future::join_all;
use serde::Serialize;
use yarvis_forge::github::{ActionsStep, FailureReason, GithubClient};
use yarvis_llm::error::{redact_secrets, tail_for_redaction};

use super::fix_checks::{check_link_root, failing_checks, link_under};
use super::types::{CheckItem, PrRef};

/// Failed jobs read in one call. Each costs two API calls and a download, and
/// a PR failing more than this usually fails them all for the same reason.
pub const MAX_JOBS: usize = 5;
/// Lines kept from the end of each failing step.
pub const MAX_LOG_LINES: usize = 200;
/// A cap on what those lines add up to, for a step that prints very long lines.
pub const MAX_LOG_CHARS: usize = 30_000;

/// One failed job's log, or why there isn't one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedJobLog {
    pub check_run_id: i64,
    pub name: String,
    pub url: Option<String>,
    /// The step whose output `log` holds; `None` when it is the job's whole log.
    pub step: Option<String>,
    pub log: Option<String>,
    /// Earlier lines were left out.
    pub truncated: bool,
    /// Why there is no log, in words for the reader.
    pub unavailable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedCiLogs {
    pub logs: Vec<FailedJobLog>,
    /// Failed jobs past [`MAX_JOBS`], not read.
    pub omitted: usize,
}

/// The logs of the failing checks GitHub ran, or of the one `only_check_run_id` names.
/// A check another app posted, or a commit status, has no log here. Refuses
/// with a reason when there's nothing to read; a job whose log can't be had
/// says why in its own entry.
pub async fn failed_ci_logs(
    client: &GithubClient,
    pr: &PrRef,
    checks: &[CheckItem],
    only_check_run_id: Option<i64>,
) -> Result<FailedCiLogs, String> {
    let PrRef::Github { owner, repo, .. } = pr else {
        return Err("CI logs can only be read from GitHub pull requests".into());
    };
    let failing: Vec<CheckItem> = failing_checks(checks)
        .into_iter()
        .filter(|c| c.check_run_id.is_some())
        .collect();
    let to_read: Vec<CheckItem> = match only_check_run_id {
        Some(id) => {
            let check = failing
                .into_iter()
                .find(|c| c.check_run_id == Some(id))
                .ok_or_else(|| {
                    format!("check run {id} is not a failing check on this pull request")
                })?;
            vec![check]
        }
        None if failing.is_empty() => {
            return Err("this pull request has no failing check runs".into());
        }
        None => failing,
    };
    let omitted = to_read.len().saturating_sub(MAX_JOBS);
    let link_root = check_link_root(pr, None);
    let logs = join_all(
        to_read
            .iter()
            .take(MAX_JOBS)
            .map(|check| job_log(client, owner, repo, &link_root, check)),
    )
    .await;
    Ok(FailedCiLogs { logs, omitted })
}

/// A check's link is kept only inside the PR's repository, as for "Fix with
/// Claude": whoever posts a check picks its link, and an agent may open it.
async fn job_log(
    client: &GithubClient,
    owner: &str,
    repo: &str,
    link_root: &str,
    check: &CheckItem,
) -> FailedJobLog {
    let id = check.check_run_id.unwrap_or_default();
    let entry = FailedJobLog {
        check_run_id: id,
        name: check.name.clone(),
        url: link_under(check.url.as_deref(), link_root),
        step: None,
        log: None,
        truncated: false,
        unavailable: None,
    };
    let without_log = |reason: String| FailedJobLog {
        unavailable: Some(reason),
        ..entry.clone()
    };
    let job = match client.actions_job(owner, repo, id).await {
        Ok(job) => job,
        Err(e) if e.reason() == Some(FailureReason::NotFound) => {
            return without_log(
                "This check wasn't run by GitHub Actions, so there is no log to read here. Open it on GitHub."
                    .into(),
            );
        }
        Err(e) => return without_log(redact_secrets(&e.to_string())),
    };
    let text = match client.actions_job_log(owner, repo, id).await {
        Ok(text) => text,
        Err(e) => return without_log(redact_secrets(&e.to_string())),
    };
    let excerpt = failing_step_excerpt(&text, &job.steps, MAX_LOG_LINES, MAX_LOG_CHARS);
    FailedJobLog {
        step: excerpt.step,
        log: Some(excerpt.text),
        truncated: excerpt.truncated,
        ..entry
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogExcerpt {
    pub step: Option<String>,
    pub text: String,
    pub truncated: bool,
}

/// The last `max_lines` of the first failed step's output, timestamps
/// dropped and secrets redacted, at most `max_chars` long. A job log is one
/// file with every line stamped, and the steps carry when they ran, so the
/// step is the lines stamped inside its window. GitHub stamps steps to the
/// second, so a line or two of the step before can come along. When no step
/// failed or none of the lines fall in its window, it is the end of the
/// whole log instead.
pub fn failing_step_excerpt(
    log: &str,
    steps: &[ActionsStep],
    max_lines: usize,
    max_chars: usize,
) -> LogExcerpt {
    let lines: Vec<&str> = log.trim_start_matches('\u{feff}').lines().collect();
    let failed = steps
        .iter()
        .find(|s| matches!(s.conclusion.as_deref(), Some("failure" | "timed_out")));
    let in_step = failed
        .and_then(step_window)
        .map(|(from, to)| lines_between(&lines, from, to))
        .unwrap_or_default();
    let (step, selected) = if in_step.is_empty() {
        (None, lines)
    } else {
        (failed.map(|s| s.name.clone()), in_step)
    };

    let unstamped: Vec<&str> = selected
        .iter()
        .map(|line| without_timestamp(line))
        .collect();
    let output = unstamped.join("\n");
    // A log can be 64 MiB, too much to redact on an async worker, and only its
    // end is shown. Redacting shortens text, so this is several times that.
    let max_bytes = max_chars.saturating_mul(8);
    // From a whole line, since the start of a cut one may be what names a secret.
    let start = match output.len().saturating_sub(max_bytes) {
        0 => 0,
        cut => output.as_bytes()[cut..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(output.len(), |i| cut + i + 1),
    };
    // Redacted before the cuts to `max_lines` and `max_chars`, so neither can
    // split a secret past recognition.
    let redacted = redact_secrets(&tail_for_redaction(&output, output.len() - start));
    let redacted_lines: Vec<&str> = redacted.split('\n').collect();
    let kept = &redacted_lines[redacted_lines.len().saturating_sub(max_lines)..];
    let mut truncated = start > 0 || kept.len() < redacted_lines.len();
    let mut text = kept.join("\n");
    let chars = text.chars().count();
    if chars > max_chars {
        // `chars > max_chars`, so the index is inside the text.
        let cut = text
            .char_indices()
            .nth(chars - max_chars)
            .map_or(0, |(i, _)| i);
        // Start on a whole line.
        let start = text[cut..].find('\n').map_or(cut, |i| cut + i + 1);
        text = text[start..].to_string();
        truncated = true;
    }
    LogExcerpt {
        step,
        text,
        truncated,
    }
}

/// From the step's start to a second past its end, the precision GitHub
/// gives. A step still running has no end.
fn step_window(step: &ActionsStep) -> Option<(DateTime<FixedOffset>, DateTime<FixedOffset>)> {
    let from = DateTime::parse_from_rfc3339(step.started_at.as_deref()?).ok()?;
    let to = match step.completed_at.as_deref() {
        Some(end) => DateTime::parse_from_rfc3339(end).ok()? + Duration::seconds(1),
        None => DateTime::<FixedOffset>::MAX_UTC.fixed_offset(),
    };
    Some((from, to))
}

/// The lines stamped in `[from, to)`. An unstamped line belongs with the line before it.
fn lines_between<'a>(
    lines: &[&'a str],
    from: DateTime<FixedOffset>,
    to: DateTime<FixedOffset>,
) -> Vec<&'a str> {
    let mut inside = false;
    lines
        .iter()
        .filter(|line| {
            if let Some(at) = timestamp(line) {
                inside = from <= at && at < to;
            }
            inside
        })
        .copied()
        .collect()
}

fn timestamp(line: &str) -> Option<DateTime<FixedOffset>> {
    let first = line.split(' ').next()?;
    DateTime::parse_from_rfc3339(first).ok()
}

fn without_timestamp(line: &str) -> &str {
    match line.split_once(' ') {
        Some((first, rest)) if timestamp(first).is_some() => rest,
        _ if timestamp(line).is_some() => "",
        _ => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(name: &str, conclusion: &str, from: &str, to: Option<&str>) -> ActionsStep {
        ActionsStep {
            number: 1,
            name: name.into(),
            conclusion: Some(conclusion.into()),
            started_at: Some(from.into()),
            completed_at: to.map(str::to_string),
        }
    }

    const LOG: &str = "\u{feff}2026-01-01T10:00:00.1000000Z ##[group]Run actions/checkout@v4
2026-01-01T10:00:01.5000000Z checked out
2026-01-01T10:00:03.0000000Z ##[group]Run cargo test
2026-01-01T10:00:04.0000000Z test a ... ok
2026-01-01T10:00:05.0000000Z test b ... FAILED
continued without a stamp
2026-01-01T10:00:06.0000000Z ##[error]Process completed with exit code 101.
2026-01-01T10:00:09.0000000Z Post job cleanup.";

    fn steps() -> Vec<ActionsStep> {
        vec![
            step(
                "Checkout",
                "success",
                "2026-01-01T10:00:00Z",
                Some("2026-01-01T10:00:02Z"),
            ),
            step(
                "Run tests",
                "failure",
                "2026-01-01T10:00:03Z",
                Some("2026-01-01T10:00:06Z"),
            ),
            step(
                "Post",
                "success",
                "2026-01-01T10:00:09Z",
                Some("2026-01-01T10:00:09Z"),
            ),
        ]
    }

    #[test]
    fn keeps_only_the_failing_steps_lines_without_their_stamps() {
        let excerpt = failing_step_excerpt(LOG, &steps(), 100, 10_000);
        assert_eq!(excerpt.step.as_deref(), Some("Run tests"));
        assert_eq!(
            excerpt.text,
            "##[group]Run cargo test\ntest a ... ok\ntest b ... FAILED\ncontinued without a stamp\n##[error]Process completed with exit code 101."
        );
        assert!(!excerpt.truncated);
    }

    #[test]
    fn keeps_the_last_lines_of_a_long_step() {
        let excerpt = failing_step_excerpt(LOG, &steps(), 2, 10_000);
        assert_eq!(
            excerpt.text,
            "continued without a stamp\n##[error]Process completed with exit code 101."
        );
        assert!(excerpt.truncated);
    }

    #[test]
    fn redacts_a_key_that_began_before_the_lines_kept() {
        let line = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";
        let log = format!(
            "start\n-----BEGIN PRIVATE KEY-----\n{line}\n{line}\nAb==\n-----END PRIVATE KEY-----\ndone"
        );
        for max_lines in 1..=7 {
            let excerpt = failing_step_excerpt(&log, &[], max_lines, 10_000);
            let whole = ["start", "[redacted-token]", "done"];
            assert_eq!(
                excerpt.text,
                whole[whole.len().saturating_sub(max_lines)..].join("\n")
            );
            assert_eq!(excerpt.truncated, max_lines < whole.len());
        }
    }

    #[test]
    fn shows_none_of_a_line_too_long_to_redact_whole() {
        let secret = "é".repeat(1_000);
        for (after, shown) in [("", ""), ("\ndone", "done")] {
            let log = format!("ok\ntoken={secret}{after}");
            let excerpt = failing_step_excerpt(&log, &[], 100, 100);
            assert_eq!(excerpt.text, shown);
            assert!(excerpt.truncated);
        }
    }

    #[test]
    fn falls_back_to_the_end_of_the_whole_log_when_no_step_failed() {
        let passing: Vec<ActionsStep> = steps()
            .into_iter()
            .map(|mut s| {
                s.conclusion = Some("success".into());
                s
            })
            .collect();
        let excerpt = failing_step_excerpt(LOG, &passing, 2, 10_000);
        assert_eq!(excerpt.step, None);
        assert_eq!(
            excerpt.text,
            "##[error]Process completed with exit code 101.\nPost job cleanup."
        );
    }

    #[test]
    fn falls_back_when_the_failing_steps_window_holds_no_lines() {
        let late = vec![step("Run tests", "failure", "2026-02-01T00:00:00Z", None)];
        let excerpt = failing_step_excerpt(LOG, &late, 1, 10_000);
        assert_eq!(excerpt.step, None);
        assert_eq!(excerpt.text, "Post job cleanup.");
    }

    #[test]
    fn a_step_still_running_runs_to_the_end_of_the_log() {
        let running = vec![step("Run tests", "failure", "2026-01-01T10:00:06Z", None)];
        let excerpt = failing_step_excerpt(LOG, &running, 100, 10_000);
        assert_eq!(
            excerpt.text,
            "##[error]Process completed with exit code 101.\nPost job cleanup."
        );
    }

    #[test]
    fn redacts_credentials_the_log_printed() {
        let log = "2026-01-01T10:00:04.0000000Z curl -H 'Authorization: Bearer abcdefghijklmnopqrstuvwxyz0123'";
        let excerpt = failing_step_excerpt(log, &steps(), 100, 10_000);
        assert!(
            !excerpt.text.contains("abcdefghijklmnopqrstuvwxyz0123"),
            "{}",
            excerpt.text
        );
    }

    #[test]
    fn counts_the_character_cap_in_characters_not_bytes() {
        let log = format!("{}\nété ✓", "é".repeat(50));
        let excerpt = failing_step_excerpt(&log, &[], 100, 10);
        assert_eq!(excerpt.text, "été ✓");
    }

    #[test]
    fn picks_the_first_failed_step_and_counts_a_timeout_as_failed() {
        let steps = vec![
            step(
                "Build",
                "timed_out",
                "2026-01-01T10:00:00Z",
                Some("2026-01-01T10:00:01Z"),
            ),
            step(
                "Run tests",
                "failure",
                "2026-01-01T10:00:03Z",
                Some("2026-01-01T10:00:06Z"),
            ),
        ];
        let excerpt = failing_step_excerpt(LOG, &steps, 100, 10_000);
        assert_eq!(excerpt.step.as_deref(), Some("Build"));
        assert_eq!(
            excerpt.text,
            "##[group]Run actions/checkout@v4\nchecked out"
        );
    }

    #[test]
    fn cuts_to_the_character_cap_on_a_line_boundary() {
        let log = format!("{}\nshort tail", "x".repeat(50));
        let excerpt = failing_step_excerpt(&log, &[], 100, 20);
        assert_eq!(excerpt.text, "short tail");
        assert!(excerpt.truncated);
    }
}
