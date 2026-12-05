//! What the fan-out backends other than Claude Code share (OpenCode, Pi): the
//! `sandbox-exec` profile each process runs under, the prompt text that says
//! where the checkout is and how to answer, and reading that answer back out
//! of the last message. Neither CLI has a structured-output tool, so the
//! answer is the last message, parsed as JSON. Ported from
//! `agentRuns/sandboxedCli.ts`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Added to the agent's prompt. The agents were written for Claude Code,
/// whose run starts in the checkout and answers through a tool. `tools` names
/// the CLI's own file tools, as the model sees them.
pub fn checkout_instructions(checkout: &str, answer_schema: &str, tools: &str) -> String {
    [
        "## Where things are".to_string(),
        String::new(),
        format!("The PR checkout is at {checkout}. It is not your working directory, so give"),
        format!("its full path, or a path inside it, to {tools}. Wherever these"),
        "instructions say the working directory, they mean the checkout.".into(),
        String::new(),
        "## Your answer".into(),
        String::new(),
        "End with your answer as your last message: one JSON object matching this JSON".into(),
        "schema, and nothing else, with no prose before or after it and no code fence.".into(),
        String::new(),
        answer_schema.to_string(),
    ]
    .join("\n")
}

/// A Seatbelt string literal.
fn sb_string(value: &str) -> Result<String, String> {
    if value.contains(['"', '\\', '\0', '\n']) {
        return Err(format!("unsafe path for the sandbox profile: {value}"));
    }
    Ok(format!("\"{value}\""))
}

/// `path` with its links resolved, or `path` itself when it doesn't exist.
pub fn realpath_or(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `/a/b/c` → `/a/b`, `/a`, `/`: what a process stats on the way to `/a/b/c`.
fn ancestors(path: &Path) -> Vec<PathBuf> {
    path.ancestors().skip(1).map(Path::to_path_buf).collect()
}

/// Folders outside the home folder that hold other people's or other runs'
/// files: the temp folder has other reviews' context folders (other PRs'
/// text, maybe from private repos), and the rest are shared with other users
/// or are external disks. The system folders a CLI needs to start stay
/// readable.
const SHARED_DIRS: [&str; 3] = ["/private/tmp", "/Users/Shared", "/Volumes"];

/// Under the home folder, denied even inside a folder that `readable` grants:
/// the CLIs' own logins, besides the caller's secret paths.
const CLI_SECRET_PATHS: [&str; 5] = [
    ".claude",
    ".agents",
    ".pi/agent",
    ".config/opencode",
    ".local/share/opencode",
];

pub struct SandboxOptions<'a> {
    /// The process's own folder: the only place it writes.
    pub root: &'a Path,
    /// Folders it may read wherever they are: the checkout, the context
    /// folder, a CLI's install.
    pub readable: &'a [PathBuf],
    /// Executables it may run besides those in `root`: the CLI, ripgrep.
    pub programs: &'a [PathBuf],
    /// Under the home folder, e.g. `.ssh`, besides the CLIs' own logins.
    pub secret_paths: &'a [&'a str],
    /// The user's home folder; a test's stand-in otherwise.
    pub home: Option<&'a Path>,
    /// The user's temp folder; a test's stand-in otherwise.
    pub temp: Option<&'a Path>,
}

/// The sandbox for one process. In the home folder, the temp folder and the
/// shared folders it reads only the `readable` folders and its programs,
/// never the secret paths; it writes only in its own folder; and it runs only
/// `programs` and what it put in that folder (the ripgrep OpenCode downloads,
/// say). The network is open, since the model is reached over it; the CLI
/// offers the model no tool that could use it.
pub fn sandbox_profile(options: &SandboxOptions) -> Result<String, String> {
    let home = realpath_or(
        &options
            .home
            .map_or_else(crate::args::home_dir, Path::to_path_buf),
    );
    let temp = realpath_or(
        &options
            .temp
            .map_or_else(std::env::temp_dir, Path::to_path_buf),
    );
    let mut denied = vec![home.clone(), temp];
    denied.extend(SHARED_DIRS.iter().map(|d| realpath_or(Path::new(d))));
    let root = realpath_or(options.root);
    let sub = |p: &Path| sb_string(&string(p)).map(|s| format!("(subpath {s})"));
    let lit = |p: &Path| sb_string(&string(p)).map(|s| format!("(literal {s})"));
    let join = |items: Vec<String>| items.join(" ");
    let all = |items: Result<Vec<String>, String>| items.map(join);

    let mut readable = vec![root.clone()];
    readable.extend(options.readable.iter().map(|p| realpath_or(p)));
    // A program is often a link (`/opt/homebrew/bin/opencode`); exec checks both names.
    let mut programs: Vec<PathBuf> = Vec::new();
    for p in options.programs {
        for name in [p.clone(), realpath_or(p)] {
            if !programs.contains(&name) {
                programs.push(name);
            }
        }
    }
    let secrets: Vec<PathBuf> = options
        .secret_paths
        .iter()
        .chain(CLI_SECRET_PATHS.iter())
        .map(|p| home.join(p))
        .collect();
    // Stat-ing the way down to what it may read has to work, or `realpath` fails.
    let metadata: BTreeSet<PathBuf> = readable
        .iter()
        .chain(programs.iter())
        .flat_map(|p| std::iter::once(p.clone()).chain(ancestors(p)))
        .collect();
    let mut allowed_reads: Vec<String> =
        readable.iter().map(|p| sub(p)).collect::<Result<_, _>>()?;
    allowed_reads.extend(
        programs
            .iter()
            .map(|p| lit(p))
            .collect::<Result<Vec<_>, _>>()?,
    );
    let mut execs: Vec<String> = programs.iter().map(|p| lit(p)).collect::<Result<_, _>>()?;
    execs.push(sub(&root)?);

    Ok([
        "(version 1)".to_string(),
        "(allow default)".into(),
        format!("(deny file-read* {})", all(denied.iter().map(|p| sub(p)).collect())?),
        format!("(allow file-read* {})", join(allowed_reads)),
        format!("(deny file-read* {})", all(secrets.iter().map(|p| sub(p)).collect())?),
        format!(
            "(allow file-read-metadata {})",
            all(metadata.iter().map(|p| lit(p)).collect())?
        ),
        "(deny file-write*)".into(),
        format!(
            "(allow file-write* {} (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/fd/\"))",
            sub(&root)?
        ),
        // A hard link inside the folder to a file outside it would make that file writable.
        "(deny file-link)".into(),
        "(deny process-exec)".into(),
        format!("(allow process-exec {})", join(execs)),
    ]
    .join("\n"))
}

/// The JSON object a model's last message holds: the whole message, or the
/// one fenced block it wrapped the object in despite being told not to.
/// `None` for anything else, so an object the model only quoted, from a file
/// it read, is never taken for its answer.
pub fn json_answer(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    let body = fenced_body(trimmed).unwrap_or(trimmed);
    match serde_json::from_str::<Value>(body) {
        Ok(value @ Value::Object(_)) => Some(value),
        _ => None,
    }
}

/// The inside of a message that is exactly one ```` ``` ```` or
/// ```` ```json ```` block.
fn fenced_body(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("```")?;
    for after_lang in [rest.strip_prefix("json"), Some(rest)]
        .into_iter()
        .flatten()
    {
        let blank = after_lang.len() - after_lang.trim_start().len();
        // The opening line ends at the last newline of the blank run after it.
        let Some(newline) = after_lang[..blank].rfind('\n') else {
            continue;
        };
        if let Some(body) = after_lang[newline + 1..].strip_suffix("\n```") {
            return Some(body);
        }
    }
    None
}

/// Whether `sandbox-exec` is here and can apply a profile. It can't inside
/// another sandbox, such as a test run under one, so tests that need it skip.
#[doc(hidden)]
pub fn sandbox_exec_works() -> bool {
    Path::new(SANDBOX_EXEC).exists()
        && std::process::Command::new(SANDBOX_EXEC)
            .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
            .output()
            .is_ok_and(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // the answer in a model's last message

    #[test]
    fn takes_the_whole_message_or_the_one_fenced_block_it_is() {
        assert_eq!(json_answer(r#"{"a": 1}"#), Some(json!({ "a": 1 })));
        assert_eq!(
            json_answer("```json\n{\"a\": 1}\n```"),
            Some(json!({ "a": 1 }))
        );
        assert_eq!(json_answer("```\n{\"a\": 1}\n```"), Some(json!({ "a": 1 })));
    }

    #[test]
    fn never_takes_an_object_from_inside_prose_which_may_be_one_the_model_quoted() {
        assert_eq!(
            json_answer(r#"The file says {"status": "pass"}, but I found a bug."#),
            None
        );
        assert_eq!(json_answer("Answer:\n```json\n{\"a\": 1}\n```"), None);
    }

    #[test]
    fn is_none_when_there_is_no_object() {
        assert_eq!(json_answer("no answer"), None);
        assert_eq!(json_answer("[1, 2]"), None);
        assert_eq!(json_answer("{not json}"), None);
    }

    #[test]
    fn refuses_a_path_that_would_break_out_of_a_profile_string() {
        let root = PathBuf::from("/tmp/x\"y");
        let err = sandbox_profile(&SandboxOptions {
            root: &root,
            readable: &[],
            programs: &[],
            secret_paths: &[],
            home: Some(Path::new("/Users/someone")),
            temp: Some(Path::new("/tmp/t")),
        })
        .unwrap_err();
        assert!(err.contains("unsafe path"));
    }
}
