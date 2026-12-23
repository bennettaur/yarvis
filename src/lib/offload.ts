import { ensureOk, sidecarFetch } from "./api";
import type { ComplexityTier } from "./complexityModels";

/**
 * How Yarvis runs tasks Claude Code sessions offload to it through the MCP
 * endpoint. Lives server-side, since the queue runs in the server.
 */
export interface OffloadConfig {
  /** Tasks running at once, across every app instance sharing the database. */
  maxConcurrent: number;
  /** How long one task may run before it fails. */
  timeoutMinutes: number;
  /** The complexity tier whose model the Yarvis agent uses. */
  yarvisTier: ComplexityTier;
}

/** The server's limits, so the form refuses what the save would. */
export const MAX_CONCURRENT_LIMIT = 8;
export const MAX_TIMEOUT_MINUTES = 120;

export async function getOffloadConfig(): Promise<OffloadConfig> {
  const res = await sidecarFetch("/api/offload/config");
  await ensureOk(res, "offload config");
  return res.json();
}

export async function saveOffloadConfig(config: OffloadConfig): Promise<OffloadConfig> {
  const res = await sidecarFetch("/api/offload/config", {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(config),
  });
  await ensureOk(res, "save offload config");
  return res.json();
}
