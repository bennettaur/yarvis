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
  if (!path || path.startsWith("~") || path.split("/").includes("..")) return null;

  /** The worktree whose path, as `nameOf` gives it, leads `path`. The longest
   *  wins, since a worktree can sit inside another one. */
  const inside = (nameOf: (worktree: WorkspaceWorktree) => string): PastedFile | null => {
    const match = worktrees
      .filter(({ worktree }) => path.startsWith(`${nameOf(worktree)}/`))
      .sort((a, b) => nameOf(b.worktree).length - nameOf(a.worktree).length)[0];
    const relative = match && path.slice(nameOf(match.worktree).length + 1);
    return relative ? { ...match, path: relative } : null;
  };

  if (path.startsWith("/")) return inside((w) => w.path);
  if (files.includes(path)) return { ...viewed, path };
  return inside((w) => w.path.split("/").pop() ?? "") ?? { ...viewed, path };
}
