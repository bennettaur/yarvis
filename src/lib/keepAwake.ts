import { ensureOk, sidecarFetch } from "./api";

/**
 * Client for keeping the server's Mac awake (`/api/keep-awake`). The server
 * holds it with `caffeinate`, so every client shares one switch and it ends
 * when the server stops.
 */

export interface KeepAwakeStatus {
  /** Whether the server can keep its machine awake at all (it needs macOS). */
  supported: boolean;
  /** The switch in the nav. */
  on: boolean;
  /** Heads-down mode is running and the settings ask to stay awake for it. */
  forHeadsDown: boolean;
  /** Whether the machine is being kept awake right now. */
  active: boolean;
}

export interface KeepAwakeConfig {
  keepDisplayOn: boolean;
  duringHeadsDown: boolean;
}

async function request<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  const res = await sidecarFetch(path, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  await ensureOk(res, `${method} ${path}`);
  return res.json() as Promise<T>;
}

export const getKeepAwake = () => request<KeepAwakeStatus>("/api/keep-awake");

export const setKeepAwake = (on: boolean) =>
  request<KeepAwakeStatus>("/api/keep-awake", "PUT", { on });

export const getKeepAwakeConfig = () => request<KeepAwakeConfig>("/api/keep-awake/config");

export const saveKeepAwakeConfig = (config: KeepAwakeConfig) =>
  request<KeepAwakeConfig>("/api/keep-awake/config", "PUT", config);

/** What the nav button's tooltip says after its label. */
export function keepAwakeHint(status: KeepAwakeStatus): string {
  if (status.on) return "on: this Mac won't sleep while idle";
  if (status.forHeadsDown) return "on while heads-down mode runs";
  return "off";
}
