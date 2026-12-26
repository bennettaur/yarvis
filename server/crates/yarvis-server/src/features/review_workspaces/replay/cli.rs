//! `yarvis-server replay`: picking the replay set, running it and printing it.

use std::io::{IsTerminal, Write};

use super::{
    Candidate, EMPTY_SET, ReplayPlan, add_replay_pr, compare_replays, plan_replay,
    remove_replay_pr, replay_candidates, replay_set, run_replay, short,
};
use crate::AppState;
use crate::features::review_workspaces::kickoff::KickoffDeps;
use crate::features::review_workspaces::service::safe_message;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayCommand {
    Candidates,
    List,
    Add {
        ref_key: String,
        head: String,
    },
    Remove {
        ref_key: String,
        head: String,
    },
    Run {
        label: String,
    },
    /// Two replays side by side, as JSON for `scripts/review/replay.ts`.
    Results {
        labels: [String; 2],
    },
}

/// Parses what follows `replay`, with `--config` already taken out.
pub fn parse(args: &[String]) -> Result<ReplayCommand, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let pr = |ref_key: &str, head: &str| (ref_key.to_string(), head.to_string());
    match words.as_slice() {
        ["candidates"] => Ok(ReplayCommand::Candidates),
        ["list"] => Ok(ReplayCommand::List),
        ["add", ref_key, head] => {
            let (ref_key, head) = pr(ref_key, head);
            Ok(ReplayCommand::Add { ref_key, head })
        }
        ["remove", ref_key, head] => {
            let (ref_key, head) = pr(ref_key, head);
            Ok(ReplayCommand::Remove { ref_key, head })
        }
        ["results", a, b] => Ok(ReplayCommand::Results {
            labels: [a.to_string(), b.to_string()],
        }),
        ["run", "--label", label] if !label.is_empty() => Ok(ReplayCommand::Run {
            label: label.to_string(),
        }),
        ["run", ..] => Err("replay run takes --label NAME and nothing else".into()),
        _ => Err(format!("unknown command: replay {}", words.join(" "))),
    }
}

/// Runs one command. `stop` resolves when the user interrupts it.
pub async fn run(
    state: &AppState,
    command: ReplayCommand,
    stop: impl Future<Output = ()>,
) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let deps = KickoffDeps::for_state(state);
    let (review, verification) = (deps.review.as_ref(), deps.verification.as_ref());
    match command {
        ReplayCommand::Candidates => {
            let candidates = replay_candidates(db).await.map_err(|e| safe_message(&e))?;
            if candidates.is_empty() {
                println!("No PR has a stored verification report yet.");
            }
            for candidate in &candidates {
                println!("{}", candidate_line(candidate));
            }
        }
        ReplayCommand::List => {
            let set = replay_set(db).await.map_err(|e| safe_message(&e))?;
            if set.is_empty() {
                println!("{EMPTY_SET}");
            }
            for pr in set {
                println!(
                    "{} {}  {}{}",
                    pr.ref_key,
                    short(&pr.head_sha),
                    printable(&pr.detail.title),
                    base_note(pr.base_recorded)
                );
            }
        }
        ReplayCommand::Add { ref_key, head } => {
            let added = add_replay_pr(state, review, verification, &ref_key, &head)
                .await
                .map_err(|e| safe_message(&e))?;
            println!(
                "Added {} {}{}",
                added.ref_key,
                short(&added.head_sha),
                base_note(added.base_recorded)
            );
        }
        ReplayCommand::Remove { ref_key, head } => {
            let removed = remove_replay_pr(state, review, &ref_key, &head)
                .await
                .map_err(|e| safe_message(&e))?;
            println!("Removed {} {}", removed.ref_key, short(&removed.head_sha));
        }
        ReplayCommand::Run { label } => {
            let plan = plan_replay(state, review, verification, &label)
                .await
                .map_err(|e| safe_message(&e))?;
            if plan.prs.is_empty() {
                println!(
                    "Nothing to run: every PR in the set already has results as {label}. \
                     Use another --label to run them again."
                );
                return Ok(());
            }
            println!("{}", plan_text(&plan));
            if !confirmed()? {
                println!("Nothing was started.");
                return Ok(());
            }
            // Not `println!`, which panics once the terminal has been closed.
            let report = |line: String| {
                let _ = writeln!(std::io::stdout(), "{}", printable(&line));
            };
            run_replay(state, review, verification, &plan, report, stop)
                .await
                .map_err(|e| safe_message(&e))?;
        }
        ReplayCommand::Results { labels } => {
            let comparison = compare_replays(db, &labels)
                .await
                .map_err(|e| safe_message(&e))?;
            println!(
                "{}",
                serde_json::to_string(&comparison).map_err(|e| e.to_string())?
            );
        }
    }
    Ok(())
}

fn base_note(recorded: bool) -> &'static str {
    if recorded {
        ""
    } else {
        "  (base worked out from git, not recorded)"
    }
}

fn candidate_line(c: &Candidate) -> String {
    let mut notes = Vec::new();
    if c.reverted {
        notes.push("reverted".to_string());
    }
    if c.answers > 0 {
        notes.push(format!("{} answered", c.answers));
    }
    if c.in_set {
        notes.push("in the set".into());
    }
    let title = match &c.title {
        Some(title) => printable(title),
        None => {
            notes.push("in no review workspace, so can't be added".into());
            String::new()
        }
    };
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!("  [{}]", notes.join(", "))
    };
    format!(
        "{} {}  {}  {title}{notes}",
        c.ref_key,
        short(&c.head_sha),
        c.first_run_at.0.format("%Y-%m-%d")
    )
}

fn plan_text(plan: &ReplayPlan) -> String {
    let mut lines: Vec<String> = plan
        .prs
        .iter()
        .map(|p| {
            format!(
                "{} {}  {} checks, about ${:.2}",
                p.pr.ref_key,
                short(&p.pr.head_sha),
                p.sections.len(),
                p.estimated_cost_usd
            )
        })
        .collect();
    let total: f64 = plan.prs.iter().map(|p| p.estimated_cost_usd).sum();
    lines.push(format!("As {}: about ${total:.2} in all", plan.label));
    lines.join("\n")
}

/// Asks on the terminal. A run costs money, so only someone at one can start it.
pub(crate) fn confirmed() -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err(
            "only you can start a replay: run this on a terminal and answer the prompt".into(),
        );
    }
    eprint!("Start it? [y/N] ");
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Other people's text on one line, without what a terminal would act on.
pub(crate) fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<ReplayCommand, String> {
        let words: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        parse(&words)
    }

    #[test]
    fn parses_each_command() {
        assert_eq!(parsed("candidates"), Ok(ReplayCommand::Candidates));
        assert_eq!(
            parsed("add gh:acme/web/12 abc1234"),
            Ok(ReplayCommand::Add {
                ref_key: "gh:acme/web/12".into(),
                head: "abc1234".into()
            })
        );
        assert_eq!(
            parsed("run --label before"),
            Ok(ReplayCommand::Run {
                label: "before".into()
            })
        );
        assert!(parsed("run").is_err());
        assert!(parsed("run --label before --yes").is_err());
        assert!(parsed("run --label").is_err());
        assert!(parsed("results before").is_err());
        assert!(parsed("").is_err());
    }

    #[test]
    fn a_title_cant_send_the_terminal_anything() {
        assert_eq!(printable("Add\u{1b}[2J a\nb"), "Add [2J a b");
    }
}
