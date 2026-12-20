//! The contract of `add_extra_worktree` (in `service.rs`), kept apart from the
//! service so the MCP tool that calls it doesn't need the whole service.

use serde::{Deserialize, Serialize};

/// A request to add a worktree that the caller can fix; its message is safe to show them.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct WorktreeRefusal(pub String);

impl WorktreeRefusal {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddExtraWorktreeInput {
    /// The repo's folder in the workspace, or its name.
    pub repo: String,
    /// The branch to check out. It must not be in the clone yet.
    pub branch: String,
    /// The remote branch a new branch starts from. Without it, `branch` is
    /// checked out from the remote when it is there, and otherwise cut from the
    /// workspace's base branch.
    pub base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddExtraWorktreeResult {
    /// The new worktree's folder.
    pub path: String,
    pub branch: String,
    /// The remote branch it was checked out from or cut from, as `origin/<name>`.
    pub started_from: String,
    /// What the agent should know before using it, when anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

const RESERVED_FIRST_SEGMENTS: [&str; 6] = ["origin", "refs", "heads", "remotes", "tags", "head"];

/// Whether git or the workspaces sharing the clone read `branch` as something
/// other than a branch, whatever its case. `origin/main` as a local branch
/// would shadow the remote-tracking ref of the same short name.
pub fn is_reserved_branch_name(branch: &str) -> bool {
    let name = branch.to_lowercase();
    let first = name.split('/').next().unwrap_or_default();
    RESERVED_FIRST_SEGMENTS.contains(&first) || name.ends_with("_head")
}

/// The existing branch `branch` would collide with, or `None`. Compared without
/// case, because the clone usually sits on a case-insensitive filesystem, where
/// `MAIN` and `main` are the same ref file. A branch can't nest under another
/// either (`stack` and `stack/two`), since one ref's file would be the other's
/// folder.
pub fn branch_collision<'a, I, S>(branch: &str, existing: I) -> Option<String>
where
    I: IntoIterator<Item = &'a S>,
    S: AsRef<str> + ?Sized + 'a,
{
    let wanted = branch.to_lowercase();
    existing.into_iter().find_map(|name| {
        let name = name.as_ref();
        let other = name.to_lowercase();
        (other == wanted
            || other.starts_with(&format!("{wanted}/"))
            || wanted.starts_with(&format!("{other}/")))
        .then(|| name.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_collision_matches_an_existing_branch_whatever_its_case_and_one_it_would_nest_with() {
        let existing = ["main", "stack", "team/feature"];
        assert_eq!(branch_collision("Main", &existing).as_deref(), Some("main"));
        assert_eq!(
            branch_collision("stack/two", &existing).as_deref(),
            Some("stack")
        );
        assert_eq!(
            branch_collision("TEAM", &existing).as_deref(),
            Some("team/feature")
        );
        assert_eq!(branch_collision("stacked", &existing), None);
    }

    #[test]
    fn branch_collision_refuses_names_git_reads_as_something_else() {
        for name in [
            "origin/main",
            "Refs/x",
            "HEAD",
            "head",
            "ORIG_HEAD",
            "tags/v1",
        ] {
            assert!(is_reserved_branch_name(name), "{name}");
        }
        assert!(!is_reserved_branch_name("originals/x"));
    }
}
