//! `yarvis-server locked-edit-guard`, as a locked builder's Claude Code runs
//! it: the hook's JSON on stdin, and an exit code of 2 to refuse.

#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn guard(workspace: &Path, input: &str) -> (Option<i32>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_yarvis-server"))
        .arg("locked-edit-guard")
        .arg(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write_call(path: &Path) -> String {
    serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Write",
        "tool_input": { "file_path": path, "content": "x" },
    })
    .to_string()
}

#[test]
fn the_guard_lets_a_workspace_write_through_and_refuses_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).unwrap();

    assert_eq!(
        guard(&workspace, &write_call(&workspace.join("a.txt"))).0,
        Some(0)
    );

    let (code, stderr) = guard(&workspace, &write_call(&dir.path().join("outside.txt")));
    assert_eq!(code, Some(2));
    assert!(stderr.contains("outside this workspace"), "{stderr}");

    // Input it can't read is refused, not let through.
    assert_eq!(guard(&workspace, "not json").0, Some(2));
}
