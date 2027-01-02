import { useCallback, useEffect, useMemo, useState } from "react";
import {
  type BuildFolderScan,
  cleanBuildFolders,
  type DiskLevel,
  type DiskStatus,
  formatGb,
  getDiskStatus,
  scanBuildFolders,
} from "../lib/disk";
import {
  getSettings,
  type Settings,
  setDiskThresholds,
  setSharedCargoTargetDir,
} from "../lib/settings";

const LEVEL_CLASS: Record<DiskLevel, string> = {
  ok: "text-zinc-300",
  warning: "text-amber-400",
  critical: "text-red-400",
};

/** A volume's level against the thresholds; a zero threshold is off. */
function levelOf(availableBytes: number, status: DiskStatus): DiskLevel {
  if (availableBytes < status.thresholds.criticalBytes) return "critical";
  if (availableBytes < status.thresholds.warningBytes) return "warning";
  return "ok";
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

/** How many of the largest build folders the scan lists. */
const LISTED_FOLDERS = 15;

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A whole number of GB, or null for a blank field. Throws on anything else. */
function parseGb(draft: string, label: string): number | null {
  const trimmed = draft.trim();
  if (!trimmed) return null;
  const value = Number(trimmed);
  if (!Number.isInteger(value) || value < 0) {
    throw new Error(`${label}: enter a whole number of GB, or leave it blank for the default.`);
  }
  return value;
}

/**
 * Free space where workspaces build, the thresholds that warn and pause new
 * agent sessions, the shared Cargo folder, and the cleanup of build folders
 * that belong to archived or merged workspaces. Sits beside Terminals because
 * parallel workspace agents are what fill the disk.
 */
export default function DiskSection() {
  const [status, setStatus] = useState<DiskStatus | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [warningDraft, setWarningDraft] = useState("");
  const [criticalDraft, setCriticalDraft] = useState("");
  const [cargoDraft, setCargoDraft] = useState("");
  const [scan, setScan] = useState<BuildFolderScan | null>(null);
  const [busy, setBusy] = useState<"thresholds" | "cargo" | "scan" | "clean" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // A save resets only the fields it saved, so edits typed in the others survive.
  const adoptThresholds = useCallback((next: Settings) => {
    setSettings(next);
    setWarningDraft(next.diskWarningFreeGb === null ? "" : String(next.diskWarningFreeGb));
    setCriticalDraft(next.diskCriticalFreeGb === null ? "" : String(next.diskCriticalFreeGb));
  }, []);

  const adoptCargo = useCallback((next: Settings) => {
    setSettings(next);
    setCargoDraft(next.sharedCargoTargetDir ?? "");
  }, []);

  const refreshStatus = useCallback(() => {
    getDiskStatus()
      .then(setStatus)
      .catch((e) => setError(message(e)));
  }, []);

  useEffect(() => {
    getSettings()
      .then((next) => {
        adoptThresholds(next);
        adoptCargo(next);
      })
      .catch((e) => setError(message(e)));
    refreshStatus();
  }, [adoptThresholds, adoptCargo, refreshStatus]);

  const run = useCallback(async (kind: NonNullable<typeof busy>, action: () => Promise<string>) => {
    setError(null);
    setNotice(null);
    setBusy(kind);
    try {
      setNotice(await action());
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(null);
    }
  }, []);

  const saveThresholds = () =>
    run("thresholds", async () => {
      const warning = parseGb(warningDraft, "Warn below");
      const critical = parseGb(criticalDraft, "Pause agents below");
      adoptThresholds(await setDiskThresholds(warning, critical));
      refreshStatus();
      return "Saved. Applies to the next check and the next agent session.";
    });

  const saveCargo = () =>
    run("cargo", async () => {
      adoptCargo(await setSharedCargoTargetDir(cargoDraft.trim() || null));
      return "Saved. Applies to terminals and agent sessions started from now on.";
    });

  const runScan = () =>
    run("scan", async () => {
      const result = await scanBuildFolders();
      setScan(result);
      return result.folders.length === 0 ? "No build folders found in any workspace." : "";
    });

  const cleanable = useMemo(
    () => scan?.folders.filter((f) => f.cleanReason !== null) ?? [],
    [scan],
  );
  const cleanableBytes = cleanable.reduce((sum, f) => sum + f.bytes, 0);

  const clean = () => {
    const ids = [...new Set(cleanable.map((f) => f.workspaceId))];
    const ok = window.confirm(
      `Delete ${plural(cleanable.length, "build folder")} (${formatGb(cleanableBytes)}) from archived or merged workspaces? They are build caches; the next build in that workspace recreates them.`,
    );
    if (!ok) return;
    run("clean", async () => {
      const outcome = await cleanBuildFolders(ids).catch((e) => {
        // The server may have deleted folders, or still be deleting them after
        // a timeout, so the old list can't be trusted.
        setScan(null);
        refreshStatus();
        throw e;
      });
      refreshStatus();
      // The folders are gone whatever the rescan does, so a failed rescan
      // clears the list rather than hiding what was removed.
      setScan(await scanBuildFolders().catch(() => null));
      const failed = outcome.errors.length ? ` ${outcome.errors.length} couldn't be removed.` : "";
      return `Removed ${plural(outcome.removed.length, "build folder")}, freeing ${formatGb(outcome.freedBytes)}.${failed}`;
    });
  };

  const input =
    "rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm outline-none focus:border-zinc-500";
  const button =
    "rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">Disk space</h2>
      <p className="mb-4 text-xs text-zinc-500">
        Each workspace builds in its own folders, so many agents at once can fill the disk. Below
        the warning line the attention bell tells you; below the pause line new agent sessions don't
        start until space recovers. Terminals always open.
      </p>

      {error && <p className="mb-3 text-sm text-red-400">{error}</p>}
      {notice && <p className="mb-3 text-sm text-emerald-400">{notice}</p>}

      {status && (
        <ul className="mb-4 space-y-1 text-sm" data-testid="disk-volumes">
          {status.volumes.map((v) => (
            <li key={v.path} className={LEVEL_CLASS[levelOf(v.availableBytes, status)]}>
              {formatGb(v.availableBytes)} free of {formatGb(v.totalBytes)}{" "}
              <span className="text-xs text-zinc-500">({v.path})</span>
            </li>
          ))}
        </ul>
      )}

      <div className="mb-4 flex flex-wrap items-end gap-2">
        <label className="text-xs text-zinc-400">
          <span className="mb-1 block uppercase tracking-wide">Warn below (GB)</span>
          <input
            type="number"
            min={0}
            aria-label="Warn below (GB)"
            value={warningDraft}
            placeholder={settings ? String(settings.defaultDiskWarningFreeGb) : ""}
            onChange={(e) => setWarningDraft(e.target.value)}
            className={`w-24 ${input}`}
          />
        </label>
        <label className="text-xs text-zinc-400">
          <span className="mb-1 block uppercase tracking-wide">Pause agents below (GB)</span>
          <input
            type="number"
            min={0}
            aria-label="Pause agents below (GB)"
            value={criticalDraft}
            placeholder={settings ? String(settings.defaultDiskCriticalFreeGb) : ""}
            onChange={(e) => setCriticalDraft(e.target.value)}
            className={`w-24 ${input}`}
          />
        </label>
        <button
          type="button"
          onClick={saveThresholds}
          disabled={settings === null || busy !== null}
          className={button}
        >
          {busy === "thresholds" ? "Saving…" : "Save thresholds"}
        </button>
        <span className="text-xs text-zinc-500">Blank uses the default; 0 turns a check off.</span>
      </div>

      <div className="mb-4">
        <label className="block text-xs text-zinc-400">
          <span className="mb-1 block uppercase tracking-wide">Shared Cargo build folder</span>
          <input
            type="text"
            aria-label="Shared Cargo build folder"
            value={cargoDraft}
            placeholder="Off: each worktree builds into its own target/"
            onChange={(e) => setCargoDraft(e.target.value)}
            className={`w-full ${input}`}
          />
        </label>
        <p className="mt-1 text-xs text-zinc-500">
          An absolute path given to workspace terminals and agent sessions as CARGO_TARGET_DIR, so
          Rust worktrees share one build folder instead of one each. Builds in different workspaces
          then wait on each other's lock, and binaries at the same path overwrite each other.
        </p>
        <button
          type="button"
          onClick={saveCargo}
          disabled={settings === null || busy !== null}
          className={`mt-2 ${button}`}
        >
          {busy === "cargo" ? "Saving…" : "Save folder"}
        </button>
      </div>

      <div>
        <button type="button" onClick={runScan} disabled={busy !== null} className={button}>
          {busy === "scan" ? "Scanning…" : "Scan build folders"}
        </button>
        {scan && scan.folders.length > 0 && (
          <>
            <table className="mt-3 w-full text-left text-xs">
              <thead className="text-zinc-500">
                <tr>
                  <th className="py-1 font-normal">Workspace</th>
                  <th className="py-1 font-normal">Folder</th>
                  <th className="py-1 text-right font-normal">Size</th>
                </tr>
              </thead>
              <tbody>
                {scan.folders.slice(0, LISTED_FOLDERS).map((f) => (
                  <tr key={f.path} className="border-t border-zinc-800 text-zinc-300">
                    <td className="py-1 pr-2">
                      {f.workspaceName}
                      {f.cleanReason && (
                        <span className="ml-2 rounded bg-zinc-800 px-1 text-zinc-400">
                          {f.cleanReason}
                        </span>
                      )}
                    </td>
                    <td className="break-all py-1 pr-2 text-zinc-500">{f.path}</td>
                    <td className="py-1 text-right">{formatGb(f.bytes)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            {scan.sharedCargoTarget && (
              <p className="mt-2 text-xs text-zinc-500">
                Shared Cargo folder: {formatGb(scan.sharedCargoTarget.bytes)} (
                {scan.sharedCargoTarget.path})
              </p>
            )}
            <button
              type="button"
              onClick={clean}
              disabled={busy !== null || cleanable.length === 0}
              className={`mt-3 ${button}`}
            >
              {busy === "clean"
                ? "Cleaning…"
                : `Clean ${cleanable.length} build folder${cleanable.length === 1 ? "" : "s"} of archived or merged workspaces (${formatGb(cleanableBytes)})`}
            </button>
          </>
        )}
      </div>
    </section>
  );
}
