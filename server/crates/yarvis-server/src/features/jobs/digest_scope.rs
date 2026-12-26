//! Which Claude Code sessions the digest's "All Yarvis workspaces" choice covers.
//!
//! A session counts when the directory it ran in, as its transcript records
//! it, is inside a workspace's folder. The names under `~/.claude/projects`
//! can't decide that: `/`, `.` and `-` all become `-` in them.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use sqlx::PgPool;

use crate::features::pr::workspace::is_pr_workspace_slug;

/// The workspace folders the choice covers.
pub struct WorkspaceFolders {
    /// The workspaces root, as configured and with symlinks resolved:
    /// transcripts record the resolved path.
    roots: Vec<PathBuf>,
    /// Folder names directly under the root.
    names: HashSet<String>,
}

#[derive(sqlx::FromRow)]
struct FolderRow {
    slug: String,
    root_path: String,
    automated: bool,
    existing_branch: bool,
}

impl FolderRow {
    /// Whether other people's text steers the workspace's sessions, which
    /// could then be summarized into guidance for the assistant.
    fn is_excluded(&self) -> bool {
        self.automated || (self.existing_branch && is_pr_workspace_slug(&self.slug))
    }
}

impl WorkspaceFolders {
    /// Archived workspaces count too: their transcripts outlive the folder.
    /// Review checkouts, `.claude-tasks` and the clones aren't in the table,
    /// so they are never covered.
    pub async fn load(db: &PgPool, root: &Path) -> sqlx::Result<Self> {
        // `denied_tools` is set only on workspaces whose sessions Yarvis starts
        // in order to read text anyone could have written (factory planners,
        // revert investigations, sessions on recurring findings). Older
        // investigations have none.
        let rows: Vec<FolderRow> = sqlx::query_as(
            "SELECT w.slug, w.root_path,
                    (w.factory_app_builder
                     OR w.factory_builder_isolation IS NOT NULL
                     OR w.code_in_container
                     OR w.denied_tools <> '{}'
                     OR EXISTS (SELECT 1 FROM factory_steps s WHERE s.workspace_id = w.id)
                     OR EXISTS (SELECT 1 FROM revert_investigations i
                                WHERE i.workspace_id = w.id)
                    ) AS automated,
                    EXISTS (SELECT 1 FROM workspace_repos r
                            WHERE r.workspace_id = w.id AND r.existing_branch) AS existing_branch
             FROM workspaces w",
        )
        .fetch_all(db)
        .await?;

        let name_of = |row: &FolderRow| {
            let inside = Path::new(&row.root_path).strip_prefix(root).ok()?;
            (inside.components().count() == 1).then(|| inside.to_string_lossy().into_owned())
        };
        // An archived workspace frees its folder name, so one name can belong
        // to several rows. One excluded row excludes the name.
        let excluded: HashSet<String> = rows
            .iter()
            .filter(|row| row.is_excluded())
            .filter_map(name_of)
            .collect();
        let names = rows
            .iter()
            .filter_map(name_of)
            .filter(|name| !excluded.contains(name))
            .collect();

        let mut roots = vec![root.to_path_buf()];
        if let Ok(resolved) = tokio::fs::canonicalize(root).await
            && resolved != root
        {
            roots.push(resolved);
        }
        Ok(Self { roots, names })
    }

    /// Whether `cwd` is a covered workspace's folder or inside one.
    pub fn contains(&self, cwd: &Path) -> bool {
        // `strip_prefix` doesn't resolve `..`, so a path using it could leave.
        if cwd.components().any(|c| c == Component::ParentDir) {
            return false;
        }
        self.roots.iter().any(|root| {
            cwd.strip_prefix(root)
                .ok()
                .and_then(|inside| inside.components().next())
                .and_then(|first| first.as_os_str().to_str())
                .is_some_and(|name| self.names.contains(name))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_whole_path_parts_only() {
        let folders = WorkspaceFolders {
            roots: vec!["/me/ws".into()],
            names: HashSet::from(["app".to_string()]),
        };
        for inside in ["/me/ws/app", "/me/ws/app/repo/src"] {
            assert!(folders.contains(Path::new(inside)), "{inside}");
        }
        for outside in [
            "/me/ws",
            "/me/ws/app-2",
            "/me/ws-app",
            "/me/ws/.review/app",
            "/me/ws/app/../.review/x",
            "/other/me/ws/app",
            "me/ws/app",
        ] {
            assert!(!folders.contains(Path::new(outside)), "{outside}");
        }
    }
}
