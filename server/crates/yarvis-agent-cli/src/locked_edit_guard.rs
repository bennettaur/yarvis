//! The PreToolUse hooks that keep a locked builder's file tools inside
//! what its sandbox allows. Claude Code's sandbox only wraps Bash, and in
//! auto mode nothing but the classifier stands between the other tools and
//! the rest of the disk. `yarvis-server locked-edit-guard <workspace>`
//! keeps Edit, Write and NotebookEdit inside the workspace;
//! `yarvis-server locked-read-guard <root>...` keeps Read, Grep, Glob and
//! LSP inside the roots its commands may read. Each gets the hook's JSON on
//! stdin.
//!
//! The hook command ends in `|| exit 2`, so any failure here (a crash, a
//! missing binary) refuses the call: Claude Code treats exit 2 as "block"
//! and every other non-zero exit as a warning that lets the call through.
//! A hook Claude Code kills for running too long also lets the call
//! through, which `|| exit 2` can't catch, so the settings give each guard
//! an explicit timeout well above what a check takes
//! (`locked_builder::GUARD_TIMEOUT_SECS`).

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
    answer(|call| check_call(call, &roots))
}

/// Reads the hook input and answers with `check`'s verdict as an exit code.
fn answer(check: impl FnOnce(&Value) -> Result<(), String>) -> i32 {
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
        .and_then(|call| check(&call))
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

/// The subcommand `yarvis-server` runs the read guard under.
pub const LOCKED_READ_GUARD_ARG: &str = "locked-read-guard";

/// The read guard: like [`run`], for the tools that read files, with the
/// roots a locked builder's commands may read as its arguments.
pub fn run_read(args: impl Iterator<Item = String>) -> i32 {
    let roots: Vec<PathBuf> = args.map(PathBuf::from).collect();
    answer(|call| check_read_call(call, &roots))
}

/// Refuses a read, search or LSP call reaching anything outside `roots`,
/// links resolved, as Bash's sandbox refuses its commands' reads: the
/// sandbox wraps only Bash, so without this the Read tool reaches the whole
/// home folder bar the named credentials. A call naming no path it can
/// check is refused, except a search with none, which runs in the workspace.
pub fn check_read_call(call: &Value, roots: &[PathBuf]) -> Result<(), String> {
    let tool = call["tool_name"].as_str().unwrap_or_default();
    let input = &call["tool_input"];
    // Every key is checked, not the first found: a tool reads the key it
    // knows, which may not be the one this guard would pick.
    let named: Vec<&str> = ["file_path", "filePath", "notebook_path", "path"]
        .iter()
        .filter_map(|key| input[key].as_str())
        .collect();
    if named.is_empty() && !matches!(tool, "Grep" | "Glob") {
        return Err(format!("{tool} names no file this guard can check"));
    }
    for path in named {
        // A relative path is taken from the session's folder, as the tool takes it.
        let path = match call["cwd"].as_str() {
            Some(cwd) if Path::new(path).is_relative() => Path::new(cwd).join(path),
            _ => PathBuf::from(path),
        };
        check_read_path(&path, roots)?;
    }
    // A Glob pattern can name a folder of its own: `/Users/x/**` or `../**`.
    if tool == "Glob" {
        let pattern = input["pattern"].as_str().unwrap_or_default();
        if Path::new(pattern)
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(format!("the pattern {pattern} climbs out of its folder"));
        }
        // Refused rather than expanded here, since the home folder is outside every root.
        if pattern.starts_with('~') {
            return Err(format!("the pattern {pattern} names the home folder"));
        }
        if pattern.starts_with('/') {
            let fixed: PathBuf = Path::new(pattern)
                .components()
                .take_while(|c| {
                    !c.as_os_str()
                        .to_string_lossy()
                        .contains(['*', '?', '[', '{'])
                })
                .collect();
            check_read_path(&fixed, roots)?;
        }
    }
    Ok(())
}

/// See [`check_read_call`]. A root may be a file, read as itself.
pub fn check_read_path(path: &Path, roots: &[PathBuf]) -> Result<(), String> {
    let real = resolve(path);
    let inside = real.as_ref().is_some_and(|real| {
        roots
            .iter()
            .filter_map(|root| resolve(root))
            .any(|root| real.starts_with(root))
    });
    if inside {
        Ok(())
    } else {
        Err(format!(
            "{} is outside what this locked factory builder may read: its workspace, its \
             repos' clones and the toolchains.",
            path.display()
        ))
    }
}

/// Names a file tool never touches at the workspace root or a repo's (one
/// folder down, where Yarvis puts each worktree): files that make git, an
/// MCP client or a version manager run something when it next starts there,
/// some of them outside the sandbox.
const NEVER_EDITED_AT_A_ROOT: [&str; 9] = [
    ".gitmodules",
    ".mcp.json",
    ".envrc",
    "mise.toml",
    ".mise.toml",
    "mise.local.toml",
    ".mise.local.toml",
    ".rtx.toml",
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
    // A second hard link may be a file outside the workspace: writing here
    // would change it too.
    if let Ok(meta) = std::fs::symlink_metadata(&real) {
        use std::os::unix::fs::MetadataExt;
        if meta.is_file() && meta.nlink() > 1 {
            return Err(refused(
                "has another hard link, which may be outside this workspace",
            ));
        }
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

    #[test]
    fn reads_reach_only_the_roots_links_resolved() {
        let (dir, ws, outside) = setup();
        let toolchain = dir.path().join("toolchain");
        let server = dir.path().join("yarvis-server");
        std::fs::create_dir_all(&toolchain).unwrap();
        std::fs::write(&server, "").unwrap();
        std::fs::write(outside.join("decoy.txt"), "").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("repo/out")).unwrap();
        let roots = [ws.clone(), toolchain.clone(), server.clone()];
        let read = |tool: &str, input: serde_json::Value| {
            check_read_call(
                &json!({ "tool_name": tool, "tool_input": input, "cwd": ws }),
                &roots,
            )
        };
        assert_eq!(
            read("Read", json!({ "file_path": ws.join("repo/src/a.rs") })),
            Ok(())
        );
        assert_eq!(
            read("Read", json!({ "file_path": toolchain.join("lib.rs") })),
            Ok(())
        );
        assert_eq!(read("Read", json!({ "file_path": server })), Ok(()));
        assert_eq!(read("Grep", json!({ "pattern": "x" })), Ok(()));
        assert_eq!(
            read("Grep", json!({ "pattern": "x", "path": "repo" })),
            Ok(())
        );
        assert_eq!(read("Glob", json!({ "pattern": "**/*.rs" })), Ok(()));
        assert_eq!(
            read("LSP", json!({ "filePath": ws.join("repo/src/a.rs") })),
            Ok(())
        );
        for (tool, input) in [
            ("Read", json!({ "file_path": outside.join("decoy.txt") })),
            (
                "Read",
                json!({ "file_path": ws.join("repo/out/decoy.txt") }),
            ),
            ("Read", json!({})),
            ("Grep", json!({ "pattern": "x", "path": outside })),
            ("Grep", json!({ "pattern": "x", "path": "../outside" })),
            ("Glob", json!({ "pattern": "**/*", "path": outside })),
            (
                "Glob",
                json!({ "pattern": format!("{}/**", outside.display()) }),
            ),
            ("Glob", json!({ "pattern": "../outside/**" })),
            ("Glob", json!({ "pattern": "/**/*.txt" })),
            ("LSP", json!({ "filePath": outside.join("decoy.txt") })),
            ("LSP", json!({ "operation": "hover" })),
            // A second path key is checked too, whichever one the tool reads.
            (
                "Grep",
                json!({ "pattern": "x", "file_path": ws.join("repo/src/a.rs"), "path": outside }),
            ),
            ("Glob", json!({ "pattern": "~/**" })),
        ] {
            assert!(read(tool, input.clone()).is_err(), "{tool} {input}");
        }
    }

    #[test]
    fn a_file_with_a_second_hard_link_is_refused() {
        let (_dir, ws, outside) = setup();
        let roots = [ws.clone()];
        std::fs::write(outside.join("decoy"), "x").unwrap();
        std::fs::hard_link(outside.join("decoy"), ws.join("repo/linked")).unwrap();
        let err = check_path(&ws.join("repo/linked"), &roots).unwrap_err();
        assert!(err.contains("hard link"), "{err}");
        std::fs::write(ws.join("repo/plain"), "x").unwrap();
        assert_eq!(check_path(&ws.join("repo/plain"), &roots), Ok(()));
    }
}
