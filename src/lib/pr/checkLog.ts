import { ensureOk, sidecarFetch } from "../api";
import type { PrRef } from "./types";

/** One failed job's log, or why there isn't one; see `GET /api/pr/check-log`. */
export interface FailedJobLog {
  checkRunId: number;
  name: string;
  url: string | null;
  /** The step `log` comes from; null when it is the end of the whole job's log. */
  step: string | null;
  log: string | null;
  /** Earlier lines were left out. */
  truncated: boolean;
  unavailable: string | null;
}

export interface FailedCiLogs {
  logs: FailedJobLog[];
  omitted: number;
}

/** The server reads logs from GitHub Actions only. */
export const canReadCheckLog = (ref: PrRef, checkRunId: number | undefined): boolean =>
  ref.provider === "github" && typeof checkRunId === "number";

/** The failing step's output of one failed check run on the PR. */
export async function fetchCheckLog(ref: PrRef, checkRunId: number): Promise<FailedJobLog> {
  if (ref.provider !== "github") throw new Error("CI logs can only be read from GitHub");
  const params = new URLSearchParams({
    provider: "github",
    owner: ref.owner,
    repo: ref.repo,
    number: String(ref.number),
    checkRunId: String(checkRunId),
  });
  const res = await sidecarFetch(`/api/pr/check-log?${params.toString()}`);
  await ensureOk(res, "read the check's log");
  const body: FailedCiLogs = await res.json();
  const log = body.logs[0];
  if (!log) throw new Error("GitHub returned no log for this check");
  return log;
}
