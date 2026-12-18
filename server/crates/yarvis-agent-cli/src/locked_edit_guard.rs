//! The PreToolUse hook that keeps a locked builder's file tools (Edit,
//! Write, NotebookEdit) inside its workspace. Claude Code's sandbox only
//! wraps Bash, and in auto mode nothing but the classifier stands between
//! those tools and the rest of the disk. `yarvis-server locked-edit-guard
//! <workspace>` runs it, with the hook's JSON on stdin.
//!
//! The hook command ends in `|| exit 2`, so any failure here (a crash, a
//! missing binary) refuses the call: Claude Code treats exit 2 as "block"
//! and every other non-zero exit as a warning that lets the call through.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The subcommand `yarvis-server` runs the guard under.
pub const LOCKED_EDIT_GUARD_ARG: &str = "locked-edit-guard";

/// The exit code that makes Claude Code refuse the tool call.
const REFUSE: i32 = 2;

/// Hook input past this is refused unread: a file tool's input is a path
/// and the new text, and Claude Code caps both well below it.
const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;

/// Reads the hook input from stdin and answers with an exit code: 0 lets
/// the call through, 2 refuses it with the reason on stderr.
pub fn run(args: impl Iterator<Item = String>) -> i32 {
    let roots: Vec<PathBuf> = args.map(PathBuf::from).collect();
    let mut input = Vec::new();
    if let Err(e) = std::io::stdin()
        .take(MAX_INPUT_BYTES)
        .read_to_end(&mut input)
    {
        eprintln!("couldn't read the tool call: {e}");
        return REFUSE;
    }
    match serde_json::from_slice::<Value>(&input)
        .map_err(|e| format!("couldn't parse the tool call: {e}"))
        .and_then(|call| check_call(&call, &roots))
    {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("{reason}");
            REFUSE
        }
    }
}

/// Refuses a file tool call whose path, once its links are resolved, is
/// outside every root, in a `.git` or `.claude` folder at any depth, or one
/// of [`NEVER_EDITED_AT_A_ROOT`] at a root.
pub fn check_call(call: &Value, roots: &[PathBuf]) -> Result<(), String> {
    let tool = call["tool_name"].as_str().unwrap_or_default();
    let input = &call["tool_input"];
    let path = match tool {
        "Edit" | "Write" | "MultiEdit" => input["file_path"].as_str(),
        "NotebookEdit" => input["notebook_path"].as_str(),
        // The hook's matcher names only the file tools.
        _ => return Ok(()),
    }
    .ok_or_else(|| format!("{tool} names no file"))?;
    check_path(Path::new(path), roots)
}

/// Names a file tool never touches at the workspace root or a repo's (one
/// folder down, where Yarvis puts each worktree): files that make git, an
/// MCP client or a version manager run something when it next starts there,
/// some of them outside the sandbox.
const NEVER_EDITED_AT_A_ROOT: [&str; 6] = [
    ".gitmodules",
    ".mcp.json",
    ".envrc",
    "mise.toml",
    ".mise.toml",
    ".tool-versions",
];

/// See [`check_call`].
pub fn check_path(path: &Path, roots: &[PathBuf]) -> Result<(), String> {
    let refused = |why: &str| {
        format!(
            "{} {why}. A locked factory builder edits only files in its workspace, never a \
             .git or .claude folder, and never the files git, an MCP client or a version \
             manager runs from at a repo's root.",
            path.display()
        )
    };
    let real = resolve(path).ok_or_else(|| refused("is outside this workspace"))?;
    let rest = roots
        .iter()
        .filter_map(|root| resolve(root))
        .find_map(|root| real.strip_prefix(&root).ok().map(Path::to_path_buf))
        .filter(|rest| !rest.as_os_str().is_empty())
        .ok_or_else(|| refused("is outside this workspace"))?;
    // Case-insensitive, as the Mac's file system is: `.GIT` is `.git`.
    let names: Vec<String> = rest
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    if names.iter().any(|name| name == ".git" || name == ".claude") {
        return Err(refused("is in a .git or .claude folder"));
    }
    let at_a_root = names.len() <= 2
        && names
            .last()
            .is_some_and(|name| NEVER_EDITED_AT_A_ROOT.contains(&name.as_str()));
    if at_a_root {
        return Err(refused(
            "is a file git, an MCP client or a version manager acts on",
        ));
    }
    Ok(())
}

/// `path` with every link resolved, for a file that may not exist yet: the
/// deepest part that exists is resolved and the rest appended. `None` for a
/// relative path, a `..` in the part that doesn't exist, or a link that
/// points nowhere.
fn resolve(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if std::fs::symlink_metadata(existing).is_ok() {
            let mut real = std::fs::canonicalize(existing).ok()?;
            for part in missing.iter().rev() {
                real.push(part);
            }
            return Some(real);
        }
        let name = existing.file_name()?;
        missing.push(name.to_owned());
        existing = existing.parent()?;
        // `file_name` is `None` for a path ending in `..`, so a `..` in the
        // missing part already returned; `.` is dropped by `Path` itself.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(workspace.join("repo/src")).unwrap();
        std::fs::create_dir_all(workspace.join(".claude")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        (dir, workspace, outside)
    }

    #[test]
    fn a_file_in_the_workspace_is_allowed_even_when_new() {
        let (_dir, ws, _) = setup();
        let roots = [ws.clone()];
        assert_eq!(check_path(&ws.join("repo/src/main.rs"), &roots), Ok(()));
        assert_eq!(check_path(&ws.join("repo/new/dir/file.rs"), &roots), Ok(()));
    }

    #[test]
    fn a_file_outside_or_in_its_claude_folder_is_refused() {
        let (_dir, ws, outside) = setup();
        let roots = [ws.clone()];
        for path in [
            outside.join("x.txt"),
            ws.join(".claude/settings.local.json"),
            ws.join(".claude/skills/x/SKILL.md"),
            ws.clone(),
            PathBuf::from("relative.txt"),
            ws.join("missing/../../outside/x.txt"),
        ] {
            assert!(check_path(&path, &roots).is_err(), "{}", path.display());
        }
    }

    #[test]
    fn a_link_out_of_the_workspace_is_followed() {
        let (_dir, ws, outside) = setup();
        let roots = [ws.clone()];
        std::os::unix::fs::symlink(&outside, ws.join("repo/out")).unwrap();
        std::os::unix::fs::symlink(ws.join(".claude"), ws.join("repo/cfg")).unwrap();
        std::os::unix::fs::symlink(outside.join("gone"), ws.join("repo/dangling")).unwrap();
        for path in [
            ws.join("repo/out/x.txt"),
            ws.join("repo/cfg/settings.local.json"),
            ws.join("repo/dangling"),
        ] {
            assert!(check_path(&path, &roots).is_err(), "{}", path.display());
        }
    }

    #[test]
    fn a_workspace_reached_through_a_link_still_counts() {
        let (dir, ws, _) = setup();
        let link = dir.path().join("ws-link");
        std::os::unix::fs::symlink(&ws, &link).unwrap();
        assert_eq!(
            check_path(&ws.join("a.txt"), std::slice::from_ref(&link)),
            Ok(())
        );
        assert_eq!(check_path(&link.join("a.txt"), &[ws]), Ok(()));
    }

    #[test]
    fn each_file_tool_is_checked_and_others_pass() {
        let (_dir, ws, outside) = setup();
        let roots = [ws];
        let out = outside.join("x.ipynb").display().to_string();
        for call in [
            json!({ "tool_name": "Write", "tool_input": { "file_path": out } }),
            json!({ "tool_name": "Edit", "tool_input": { "file_path": out } }),
            json!({ "tool_name": "NotebookEdit", "tool_input": { "notebook_path": out } }),
            json!({ "tool_name": "Write", "tool_input": {} }),
        ] {
            assert!(check_call(&call, &roots).is_err(), "{call}");
        }
        let bash = json!({ "tool_name": "Bash", "tool_input": { "command": "ls" } });
        assert_eq!(check_call(&bash, &roots), Ok(()));
    }

    #[test]
    fn git_and_claude_folders_are_refused_at_any_depth_in_any_case() {
        let (_dir, ws, _) = setup();
        let roots = [ws.clone()];
        for path in [
            ws.join(".git"),
            ws.join("repo/.git"),
            ws.join("repo/.GIT/config"),
            ws.join("repo/vendor/lib/.git/hooks/pre-commit"),
            ws.join("repo/.claude/settings.json"),
            ws.join("repo/sub/.Claude/skills/x/SKILL.md"),
            ws.join(".CLAUDE/settings.local.json"),
        ] {
            assert!(check_path(&path, &roots).is_err(), "{}", path.display());
        }
        // Names that only start like them are ordinary files.
        assert_eq!(check_path(&ws.join("repo/.github/ci.yml"), &roots), Ok(()));
        assert_eq!(check_path(&ws.join("repo/.gitignore"), &roots), Ok(()));
    }

    #[test]
    fn what_git_or_a_version_manager_runs_from_is_refused_at_a_root() {
        let (_dir, ws, _) = setup();
        let roots = [ws.clone()];
        for name in NEVER_EDITED_AT_A_ROOT {
            for path in [ws.join(name), ws.join("repo").join(name)] {
                assert!(check_path(&path, &roots).is_err(), "{}", path.display());
            }
            let upper = ws.join("repo").join(name.to_ascii_uppercase());
            assert!(check_path(&upper, &roots).is_err(), "{}", upper.display());
            // Deeper in a repo it is an ordinary file.
            let deep = ws.join("repo/src").join(name);
            assert_eq!(check_path(&deep, &roots), Ok(()), "{}", deep.display());
        }
    }
}
