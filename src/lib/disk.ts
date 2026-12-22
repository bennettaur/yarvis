import { ensureOk, sidecarFetch } from "./api";

/**
 * Disk space where workspaces build (`features/workspaces/disk.rs`): free
 * space on the watched volumes, the largest build folders in workspaces, and
 * the user-triggered cleanup of those that belong to archived or merged
 * workspaces. Nothing is ever deleted without that click.
 */

export type DiskLevel = "ok" | "warning" | "critical";

export interface DiskVolume {
  /** The watched folder this volume was measured at. */
  path: string;
  availableBytes: number;
  totalBytes: number;
}

export interface DiskStatus {
  volumes: DiskVolume[];
  /** In force, in bytes; zero turns that check off. */
  thresholds: { warningBytes: number; criticalBytes: number };
  /** The tightest volume's level. */
  level: DiskLevel;
}

export interface BuildFolder {
  workspaceId: string;
  workspaceName: string;
  workspaceStatus: string;
  /** Set when the cleanup may remove it. */
  cleanReason: "archived" | "merged" | null;
  path: string;
  kind: "cargo" | "swiftpm";
  bytes: number;
}

export interface BuildFolderScan {
  /** Largest first. */
  folders: BuildFolder[];
  /** The shared Cargo folder's size, when one is set and exists. */
  sharedCargoTarget: { path: string; bytes: number } | null;
}

export interface CleanOutcome {
  removed: { path: string; bytes: number }[];
  skipped: { workspaceId: string; reason: string }[];
  errors: { path: string; message: string }[];
  freedBytes: number;
}

export async function getDiskStatus(): Promise<DiskStatus> {
  const res = await sidecarFetch("/api/workspaces/disk");
  await ensureOk(res, "read disk space");
  return res.json();
}

/** Walks every workspace folder and measures what it finds, so it can take a while. */
export async function scanBuildFolders(): Promise<BuildFolderScan> {
  const res = await sidecarFetch("/api/workspaces/disk/build-folders");
  await ensureOk(res, "scan build folders");
  return res.json();
}

/** Removes the build folders of these workspaces. The server checks each again
 * and skips any that is no longer archived or merged. */
export async function cleanBuildFolders(workspaceIds: string[]): Promise<CleanOutcome> {
  const res = await sidecarFetch("/api/workspaces/disk/build-folders/clean", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ workspaceIds }),
  });
  await ensureOk(res, "clean build folders");
  return res.json();
}

/** Bytes as GB with one decimal, the unit the thresholds are set in. */
export function formatGb(bytes: number): string {
  return `${(bytes / 1e9).toFixed(1)} GB`;
}
