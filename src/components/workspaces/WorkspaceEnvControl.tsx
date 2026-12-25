import { useState } from "react";
import {
  fillWorkspaceEnv,
  removeWorkspaceEnv,
  type WorkspaceRepoDetail,
} from "../../lib/workspaces";

const BUTTON =
  "rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";

function formatExpiry(iso: string): string {
  return new Date(iso).toLocaleString([], {
    weekday: "short",
    hour: "numeric",
    minute: "2-digit",
  });
}

/**
 * Fills a repo's env template from 1Password into its worktree, and removes
 * the file again. Shows where the file is, never what is in it.
 */
export default function WorkspaceEnvControl({
  workspaceId,
  repo,
  canFill,
  onChanged,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  /** False while the repo or workspace isn't ready; a file still there can be removed. */
  canFill: boolean;
  onChanged: () => Promise<void> | void;
}) {
  const [busy, setBusy] = useState<"fill" | "remove" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const file = repo.envFile;
  const fillable = canFill && Boolean(repo.repo.envTemplate);
  if (!fillable && !file) return null;

  const run = async (action: "fill" | "remove") => {
    setBusy(action);
    setError(null);
    try {
      if (action === "fill") await fillWorkspaceEnv(workspaceId, repo.id);
      else await removeWorkspaceEnv(workspaceId, repo.id);
      await onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      {file && (
        <span className="text-zinc-500">
          <span className="font-mono">{file.path}</span> filled
          {file.expiresAt && `, removed ${formatExpiry(file.expiresAt)}`}
        </span>
      )}
      {fillable && (
        <button
          type="button"
          disabled={busy !== null}
          onClick={() => void run("fill")}
          title="Reads this repo's env template from 1Password and writes it into the worktree. Anything running there, coding agents included, can read the file."
          className={BUTTON}
        >
          {busy === "fill"
            ? "Waiting for 1Password…"
            : file
              ? "Refill"
              : `Fill ${repo.repo.envPath ?? ".env"}`}
        </button>
      )}
      {file && (
        <button
          type="button"
          disabled={busy !== null}
          onClick={() => void run("remove")}
          className={BUTTON}
        >
          {busy === "remove" ? "Removing…" : "Remove secrets"}
        </button>
      )}
      {error && (
        <span role="alert" className="text-red-400">
          {error}
        </span>
      )}
    </>
  );
}
