#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Output};

/// Enough identity to commit in a throwaway repo, with the developer's own
/// config kept out: commit signing would prompt, and `core.quotePath` would
/// change the very output under test.
pub const GIT_TEST_ENV: [(&str, &str); 6] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.com"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.com"),
];

/// Runs git in `cwd` with the test identity, without checking the exit.
pub fn git_raw(cwd: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .envs(GIT_TEST_ENV)
        .output()
        .expect("git runs")
}

/// Runs git in `cwd` with the test identity and answers with its stdout.
pub fn git(cwd: &Path, args: &[&str]) -> String {
    let out = git_raw(cwd, args);
    assert!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}
