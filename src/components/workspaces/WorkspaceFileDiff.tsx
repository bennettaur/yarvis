import { useCallback, useEffect, useMemo, useState } from "react";
import { isMarkdownPath } from "../../lib/markdownFile";
import { useReviewComments } from "../../lib/workspaceReview";
import { type WorkspaceFile, workspaceRepoFile, workspaceRepoFileDiff } from "../../lib/workspaces";
import { DiffPreviewToggle, MarkdownPreview } from "../diff/MarkdownPreview";
import LoadingIndicator from "../LoadingIndicator";
import ReviewDiffBody from "./ReviewDiffBody";

/**
 * A workspace diff tab's body: loads the unified diff for one changed file in a
 * repo's worktree and renders it with the self-review comment layer, so the
 * work can be reviewed here rather than on a PR. The diff is fetched live (the
 * worktree keeps changing as work continues), so a manual refresh button lets
 * the user re-pull without reopening the tab.
 *
 * A diff from one of the repo's other worktrees has no comment layer: comments
 * are filed against the workspace repo and a path, so one left here would show
 * up on the primary worktree's copy of the file instead.
 */
export default function WorkspaceFileDiff({
  workspaceId,
  repoId,
  path,
  worktree,
}: {
  workspaceId: string;
  repoId: string;
  path: string;
  /** One of the repo's other worktrees; the primary one when unset. */
  worktree?: string;
}) {
  const [patch, setPatch] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const review = useReviewComments(workspaceId);
  const canPreview = isMarkdownPath(path);
  const [preview, setPreview] = useState(false);
  // The worktree's current copy, read only while the preview is showing.
  const [file, setFile] = useState<WorkspaceFile | null>(null);
  const [fileError, setFileError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const diff = await workspaceRepoFileDiff(workspaceId, repoId, path, worktree);
      setPatch(diff.patch);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }, [workspaceId, repoId, path, worktree]);

  const loadFile = useCallback(async () => {
    try {
      setFile(await workspaceRepoFile(workspaceId, repoId, path, worktree));
      setFileError(null);
    } catch (e) {
      setFileError(e instanceof Error ? e.message : String(e));
    }
  }, [workspaceId, repoId, path, worktree]);

  const showPreview = canPreview && preview;

  useEffect(() => {
    if (showPreview) void loadFile();
  }, [showPreview, loadFile]);

  const refresh = () => {
    void load();
    if (showPreview) void loadFile();
  };

  useEffect(() => {
    void load();
  }, [load]);

  const fileComments = useMemo(
    () =>
      worktree
        ? []
        : review.comments.filter((c) => c.workspaceRepoId === repoId && c.path === path),
    [review.comments, repoId, path, worktree],
  );

  return (
    <div className="flex h-full min-h-0 flex-col bg-zinc-950">
      <div className="flex shrink-0 items-center gap-2 border-b border-zinc-800 px-3 py-1.5">
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-zinc-300" title={path}>
          {path}
        </span>
        {fileComments.length > 0 && (
          <span className="shrink-0 text-xs text-zinc-500">
            {fileComments.length} {fileComments.length === 1 ? "comment" : "comments"}
          </span>
        )}
        {canPreview && <DiffPreviewToggle preview={preview} onChange={setPreview} />}
        <button
          type="button"
          onClick={refresh}
          disabled={loading}
          className="shrink-0 rounded border border-zinc-700 px-2 py-0.5 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
        >
          {loading ? "Refreshing…" : "Refresh"}
        </button>
      </div>
      {review.error && <p className="shrink-0 px-3 py-1 text-xs text-red-400">{review.error}</p>}
      <div className="min-h-0 flex-1">
        {showPreview ? (
          <PreviewBody file={file} error={fileError} />
        ) : error ? (
          <p className="p-3 text-xs text-red-400">{error}</p>
        ) : patch === null ? (
          <LoadingIndicator className="p-3 text-xs text-zinc-500" label="Loading diff…" />
        ) : (
          <ReviewDiffBody
            patch={patch}
            path={path}
            workspaceRepoId={repoId}
            comments={fileComments}
            onAdd={worktree ? undefined : review.add}
            onToggleResolved={(comment) => void review.toggleResolved(comment)}
            onDelete={(comment) => void review.remove(comment.id)}
          />
        )}
      </div>
    </div>
  );
}

function PreviewBody({ file, error }: { file: WorkspaceFile | null; error: string | null }) {
  if (error) return <p className="p-3 text-xs text-red-400">{error}</p>;
  if (!file)
    return <LoadingIndicator className="p-3 text-xs text-zinc-500" label="Loading file…" />;
  if (file.content == null) {
    return <p className="p-3 text-xs text-zinc-500">This file can't be shown as text.</p>;
  }
  return (
    <div className="h-full overflow-auto">
      <MarkdownPreview content={file.content} />
    </div>
  );
}
