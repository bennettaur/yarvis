//! Where review clones, checkouts and Ask Claude folders live. Every function
//! takes the workspaces root (`state.workspaces.root()`).

use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::{ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr};
use crate::features::pr::types::PrRef;
use crate::features::workspaces::service::is_safe_path_segment;

/// The clone for a PR's repo. One folder per identity segment rather than a
/// joined name, since `a-b/c` and `a/b-c` would otherwise share a folder.
/// Lower-cased because both providers treat these names case-insensitively.
pub fn review_clone_path(root: &Path, pr_ref: &PrRef) -> ReviewResult<PathBuf> {
    let segments: Vec<String> = match pr_ref {
        PrRef::Github { owner, repo, .. } => vec!["github".into(), owner.clone(), repo.clone()],
        PrRef::Azure {
            org, project, repo, ..
        } => vec!["azure".into(), org.clone(), project.clone(), repo.clone()],
    }
    .into_iter()
    .map(|s| s.to_lowercase())
    .collect();
    if !segments.iter().all(|s| is_safe_path_segment(s)) {
        return Err(ReviewWorkspaceError::bad_request(format!(
            "unsafe repository name in {}",
            pr_ref.key()
        )));
    }
    let mut path = root.join(".review-repos");
    path.extend(segments);
    Ok(path)
}

/// The folder holding every review workspace's folder.
pub fn review_workspaces_root(root: &Path) -> PathBuf {
    root.join(".review")
}

/// The folder holding one review workspace's worktrees.
pub fn review_workspace_dir(root: &Path, id: Uuid) -> PathBuf {
    review_workspaces_root(root).join(id.to_string())
}

/// The folder a workspace's Ask Claude session starts in, outside every
/// checkout (`claude_session.rs`). Archiving removes it.
pub fn review_session_folder(root: &Path, id: Uuid) -> PathBuf {
    root.join(".review-sessions").join(id.to_string())
}

/// Where the core writes the Ask Claude session's settings and prompt files,
/// `.ask-claude` in the review workspace's folder; matches `review_files_dir`
/// in `pty/review.rs`. Archiving removes it.
pub fn review_session_files_dir(root: &Path, id: Uuid) -> PathBuf {
    review_workspace_dir(root, id).join(".ask-claude")
}

/// A DOM-id-safe variant of the ref key, matching the frontend's `refDomKey`.
pub fn ref_dom_key(pr_ref: &PrRef) -> String {
    pr_ref
        .key()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Refuses unless the PR's worktree path sits directly in its workspace's
/// folder. Checked before anything is checked out, run or deleted there, so
/// a row that somehow named another path can't point any of those at the
/// rest of the disk.
pub fn assert_worktree_in_workspace(root: &Path, pr: &ReviewWorkspacePr) -> ReviewResult<()> {
    let worktree = absolute(Path::new(&pr.worktree_path));
    let parent = worktree.parent().map(Path::to_path_buf);
    if parent != Some(absolute(&review_workspace_dir(root, pr.workspace_id))) {
        return Err(ReviewWorkspaceError::internal(format!(
            "{} is not in this review workspace's folder; left in place",
            pr.worktree_path
        )));
    }
    Ok(())
}

/// `path` made absolute and with `.` and `..` folded, without touching the
/// disk, as Node's `path.resolve` does.
fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn azure() -> PrRef {
        PrRef::Azure {
            org: "Org".into(),
            project: "My Project".into(),
            repo: "R&D".into(),
            pr_id: 7,
        }
    }

    #[test]
    fn gives_azure_four_lower_cased_segments_and_github_three() {
        let root = Path::new("/root");
        assert_eq!(
            review_clone_path(root, &azure()).unwrap(),
            PathBuf::from("/root/.review-repos/azure/org/my project/r&d")
        );
        let github = PrRef::Github {
            owner: "A-b".into(),
            repo: "C".into(),
            number: 1,
        };
        assert_eq!(
            review_clone_path(root, &github).unwrap(),
            PathBuf::from("/root/.review-repos/github/a-b/c")
        );
    }

    #[test]
    fn refuses_a_repo_name_that_would_climb_out_of_the_root() {
        let github = PrRef::Github {
            owner: "..".into(),
            repo: "c".into(),
            number: 1,
        };
        assert!(review_clone_path(Path::new("/root"), &github).is_err());
    }

    #[test]
    fn ref_dom_key_keeps_only_id_safe_characters() {
        assert_eq!(ref_dom_key(&azure()), "az-Org-My-Project-R-D-7");
    }
}
