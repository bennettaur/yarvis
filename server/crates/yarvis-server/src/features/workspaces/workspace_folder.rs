//! Deleting a workspace's own folder once its worktrees are gone, so an
//! archive leaves nothing behind in the workspaces root.
//! Ported from `sidecar/src/workspaces/workspaceFolder.ts`.

use std::path::Path;

use super::service::session_side::user_claude_entries;

/// What Yarvis writes at a workspace root, plus Finder's `.DS_Store`.
/// `.claude` is shared with the user, so what they put in it is checked
/// separately.
const YARVIS_ROOT_ENTRIES: [&str; 6] = [
    ".claude",
    ".mcp.json",
    ".yarvis",
    "AGENTS.md",
    "CLAUDE.md",
    ".DS_Store",
];

fn is_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Deletes the workspace folder at `root`. Without `force`, it fails if
/// anything besides Yarvis's own files is still there, listing those entries,
/// so notes or a stray checkout an agent left aren't lost without the user
/// seeing them.
///
/// `slug` bounds the delete: the folder must be named after it, and a slug is
/// one plain path segment, so a bad `root` can't take a parent with it.
pub async fn remove_workspace_folder(root: &Path, slug: &str, force: bool) -> Result<(), String> {
    if tokio::fs::symlink_metadata(root).await.is_err() {
        return Ok(());
    }
    if !is_slug(slug) || root.file_name().and_then(|n| n.to_str()) != Some(slug) {
        return Err(format!(
            "{} isn't named after its workspace, so it was left in place",
            root.display()
        ));
    }
    let mut leftover: Vec<String> = std::fs::read_dir(root)
        .map_err(|e| e.to_string())?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !YARVIS_ROOT_ENTRIES.contains(&name.as_str()))
        .collect();
    leftover.extend(
        user_claude_entries(root)
            .into_iter()
            .map(|entry| format!(".claude/{entry}")),
    );
    if !leftover.is_empty() && !force {
        leftover.sort();
        return Err(format!(
            "files are still in the workspace folder ({}) — force remove to delete them",
            leftover.join(", ")
        ));
    }
    // Async, so deleting a leftover checkout's `node_modules` doesn't stall
    // other requests.
    match tokio::fs::remove_dir_all(root).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{create_dir, create_dir_all, remove_dir_all, write};
    use std::path::PathBuf;

    use super::*;

    /// A workspace folder holding what provisioning writes.
    fn workspace_folder(parent: &tempfile::TempDir) -> PathBuf {
        let root = parent.path().join("my-work");
        create_dir_all(root.join(".claude").join("skills")).unwrap();
        create_dir(root.join(".yarvis")).unwrap();
        write(root.join(".yarvis").join("brief.md"), "").unwrap();
        write(root.join("AGENTS.md"), "").unwrap();
        write(root.join("CLAUDE.md"), "@AGENTS.md").unwrap();
        write(root.join(".mcp.json"), "{}").unwrap();
        root
    }

    #[tokio::test]
    #[ignore = "needs claude_assets::user_claude_entries (1B)"]
    async fn deletes_a_folder_holding_only_what_yarvis_wrote() {
        let parent = tempfile::tempdir().unwrap();
        let root = workspace_folder(&parent);
        remove_workspace_folder(&root, "my-work", false)
            .await
            .unwrap();
        assert!(!root.exists());
    }

    #[tokio::test]
    #[ignore = "needs claude_assets::user_claude_entries (1B)"]
    async fn names_what_else_is_there_without_force_and_deletes_it_with_force() {
        let parent = tempfile::tempdir().unwrap();
        let root = workspace_folder(&parent);
        write(root.join("notes.md"), "").unwrap();
        create_dir(root.join("femr-wire")).unwrap();

        let error = remove_workspace_folder(&root, "my-work", false)
            .await
            .unwrap_err();
        assert!(error.contains("(femr-wire, notes.md)"), "{error}");
        assert!(root.join("notes.md").exists());

        remove_workspace_folder(&root, "my-work", true)
            .await
            .unwrap();
        assert!(!root.exists());
    }

    #[tokio::test]
    #[ignore = "needs claude_assets::user_claude_entries (1B)"]
    async fn counts_the_users_own_entries_in_claude_as_leftover_but_not_yarvis_or_claude_code_files()
     {
        let parent = tempfile::tempdir().unwrap();
        let root = workspace_folder(&parent);
        let claude = root.join(".claude");
        create_dir(claude.join("skills").join("copied")).unwrap();
        create_dir(claude.join("skills").join("mine")).unwrap();
        write(
            claude.join(".yarvis-copied.json"),
            r#"{"skills":["copied"],"agents":[]}"#,
        )
        .unwrap();
        write(claude.join("settings.json"), "{}").unwrap();
        write(claude.join("settings.local.json"), "{}").unwrap();
        create_dir(claude.join(".cc-writes")).unwrap();
        write(claude.join("notes.md"), "").unwrap();

        let error = remove_workspace_folder(&root, "my-work", false)
            .await
            .unwrap_err();
        assert!(
            error.contains("(.claude/notes.md, .claude/skills/mine)"),
            "{error}"
        );
    }

    #[tokio::test]
    #[ignore = "needs claude_assets::user_claude_entries (1B)"]
    async fn deletes_finders_ds_store_and_a_folder_with_no_claude() {
        let parent = tempfile::tempdir().unwrap();
        let root = workspace_folder(&parent);
        write(root.join(".DS_Store"), "").unwrap();
        remove_dir_all(root.join(".claude")).unwrap();
        remove_workspace_folder(&root, "my-work", false)
            .await
            .unwrap();
        assert!(!root.exists());
    }

    #[tokio::test]
    #[ignore = "needs claude_assets::user_claude_entries (1B)"]
    async fn counts_a_claude_skills_that_isnt_a_folder_as_the_users() {
        let parent = tempfile::tempdir().unwrap();
        let root = workspace_folder(&parent);
        remove_dir_all(root.join(".claude").join("skills")).unwrap();
        write(root.join(".claude").join("skills"), "").unwrap();
        let error = remove_workspace_folder(&root, "my-work", false)
            .await
            .unwrap_err();
        assert!(error.contains("(.claude/skills)"), "{error}");
    }

    #[tokio::test]
    async fn does_nothing_when_the_folder_is_already_gone() {
        let parent = tempfile::tempdir().unwrap();
        let root = workspace_folder(&parent);
        remove_dir_all(&root).unwrap();
        remove_workspace_folder(&root, "my-work", false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn never_deletes_a_folder_that_isnt_named_after_the_workspace_even_with_force() {
        let parent = tempfile::tempdir().unwrap();
        let root = workspace_folder(&parent);
        for slug in ["other", "..", ""] {
            let error = remove_workspace_folder(&root, slug, true)
                .await
                .unwrap_err();
            assert!(error.contains("isn't named after its workspace"), "{error}");
        }
        assert!(root.exists());
    }
}
