import type { WorkspaceWorktree } from "./workspaces";

/** One worktree a pasted path may point into. */
export interface RepoWorktree {
  repoId: string;
  worktree: WorkspaceWorktree;
}

export interface PastedFile extends RepoWorktree {
  /** Relative to the worktree, as the file routes take it. */
  path: string;
}

/** Quotes and backticks a path often brings along when it's copied from chat or a shell. */
const WRAPPING = /^(["'`])(.*)\1$/;

/**
 * Finds the worktree file a pasted path names: a full path, one relative to
 * the worktree on screen, or one relative to the workspace folder, which is
 * where its agent session runs. Null when it names nothing in a worktree.
 *
 * This only picks which worktree to ask. Whether the file may be read is the
 * server's decision, symlinks included.
 *
 * `files` is the listing of the worktree on screen. A repo can hold a folder
 * with its own name (`web/web/…`), and a listed file settles which one is meant.
 */
export function locatePastedPath(
  pasted: string,
  worktrees: RepoWorktree[],
  viewed: RepoWorktree,
  files: string[],
): PastedFile | null {
  const path = pasted.trim().replace(WRAPPING, "$2").trim().replace(/^\.\//, "");
  // The client doesn't know the server's home folder, so it can't expand `~`.
  if (!path || path.startsWith("~") || path.split("/").includes("..")) return null;

  /** The worktree a full path is in. The longest match wins, since a worktree can sit inside another one. */
  const inside = (fullPath: string): PastedFile | null => {
    const match = worktrees
      .filter(({ worktree }) => fullPath.startsWith(`${worktree.path}/`))
      .sort((a, b) => b.worktree.path.length - a.worktree.path.length)[0];
    const relative = match && fullPath.slice(match.worktree.path.length + 1);
    return relative ? { ...match, path: relative } : null;
  };

  if (path.startsWith("/")) return inside(path);
  if (files.includes(path)) return { ...viewed, path };
  // Each repo's own worktree sits directly in the workspace folder.
  const primary = worktrees.find(({ worktree }) => worktree.primary)?.worktree.path;
  const workspaceFolder = primary?.slice(0, primary.lastIndexOf("/"));
  const fromFolder = workspaceFolder ? inside(`${workspaceFolder}/${path}`) : null;
  return fromFolder ?? { ...viewed, path };
}
