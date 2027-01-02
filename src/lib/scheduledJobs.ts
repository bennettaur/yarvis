import { sidecarFetch } from "./api";

/**
 * Client for the user's scheduled agent jobs: a cron schedule, a prompt, and
 * the agent that runs it, plus the history of what each run answered.
 *
 * Separate from `lib/agents`, which covers the jobs the app ships as code. Those
 * are a configuration surface — is the nightly digest running — while these are
 * the user's own work, created and read from the Automations page.
 */

/** The modes `claude --permission-mode` accepts, in the order the editor offers
 *  them. Mirrors `CLAUDE_PERMISSION_MODES` in the server, which validates. */
export const CLAUDE_PERMISSION_MODES = [
  "acceptEdits",
  "auto",
  "bypassPermissions",
  "manual",
  "dontAsk",
  "plan",
] as const;

export type ClaudePermissionMode = (typeof CLAUDE_PERMISSION_MODES)[number];

/**
 * Modes that let a headless run act without asking anyone. The editor says so
 * beside the choice: on a schedule, with nobody watching, this is the setting
 * that decides how much a poisoned file in the working directory can do.
 */
export const UNATTENDED_PERMISSION_MODES: ReadonlySet<string> = new Set([
  "bypassPermissions",
  "dontAsk",
]);

/** Which agent runs the job, and what that agent needs to know. */
export type AgentJobTarget =
  | { kind: "yarvis"; specialist: string | null }
  | {
      kind: "claude-code";
      /** Absolute directory the headless session starts in. */
      cwd: string;
      model: string | null;
      permissionMode: ClaudePermissionMode | null;
    };

export type AgentJobKind = AgentJobTarget["kind"];

export interface ScheduledJob {
  id: string;
  name: string;
  description: string | null;
  cron: string;
  prompt: string;
  enabled: boolean;
  target: AgentJobTarget;
  createdAt: string;
  updatedAt: string;
}

export interface ScheduledJobRun {
  id: string;
  jobId: string;
  trigger: "schedule" | "manual";
  status: "running" | "ok" | "error";
  output: string | null;
  error: string | null;
  startedAt: string;
  finishedAt: string | null;
}

export interface ScheduledJobStatus {
  job: ScheduledJob;
  /** Null for a disabled job, or one whose expression no longer parses. */
  nextRunAt: string | null;
  cronValid: boolean;
  lastRun: ScheduledJobRun | null;
  running: boolean;
}

/** The fields the editor submits; the id and timestamps are the server's. */
export interface ScheduledJobInput {
  name: string;
  description: string | null;
  cron: string;
  prompt: string;
  enabled: boolean;
  target: AgentJobTarget;
}

export interface RunOutcome {
  ran: boolean;
  status: "ok" | "error" | "skipped" | "busy";
  detail?: string;
}

const send = (path: string, method: string, body?: unknown): Promise<Response> =>
  sidecarFetch(path, {
    method,
    headers: body ? { "Content-Type": "application/json" } : undefined,
    body: body ? JSON.stringify(body) : undefined,
  });

async function readJson<T>(res: Response, path: string, method: string): Promise<T> {
  if (!res.ok) {
    const detail = await res.text().catch(() => "");
    throw new Error(
      `${method} ${path} → ${res.status}${detail ? `: ${detail.slice(0, 200)}` : ""}`,
    );
  }
  return res.json();
}

const request = async <T>(path: string, method = "GET", body?: unknown): Promise<T> =>
  readJson<T>(await send(path, method, body), path, method);

export const listScheduledJobs = async (): Promise<ScheduledJobStatus[]> =>
  (await request<{ jobs: ScheduledJobStatus[] }>("/api/jobs/agent-jobs")).jobs;

export const createScheduledJob = async (input: ScheduledJobInput): Promise<ScheduledJob> =>
  (await request<{ job: ScheduledJob }>("/api/jobs/agent-jobs", "POST", input)).job;

export const updateScheduledJob = async (
  id: string,
  input: ScheduledJobInput,
): Promise<ScheduledJob> =>
  (await request<{ job: ScheduledJob }>(`/api/jobs/agent-jobs/${id}`, "PUT", input)).job;

/** Changes only the switch, so an old copy of the job here can't undo a newer edit. */
export const setScheduledJobEnabled = async (id: string, enabled: boolean): Promise<ScheduledJob> =>
  (await request<{ job: ScheduledJob }>(`/api/jobs/agent-jobs/${id}/enabled`, "PUT", { enabled }))
    .job;

export const deleteScheduledJob = (id: string): Promise<{ deleted: boolean }> =>
  request(`/api/jobs/agent-jobs/${id}`, "DELETE");

export const listScheduledJobRuns = async (id: string): Promise<ScheduledJobRun[]> =>
  (await request<{ runs: ScheduledJobRun[] }>(`/api/jobs/agent-jobs/${id}/runs`)).runs;

/**
 * Runs a job now, schedule or not. "busy" means a copy is already in flight;
 * the server sends it with a 409, which is an outcome to show, not a failure.
 */
export async function runScheduledJob(id: string): Promise<RunOutcome> {
  const path = `/api/jobs/agent-jobs/${id}/run`;
  const res = await send(path, "POST", {});
  if (res.status === 409) {
    const outcome: RunOutcome | null = await res
      .clone()
      .json()
      .catch(() => null);
    if (outcome?.status === "busy") return outcome;
  }
  return readJson(res, path, "POST");
}

/** A blank job, for the editor's "new job" state. */
export function emptyJobInput(): ScheduledJobInput {
  return {
    name: "",
    description: null,
    // Weekday mornings: a schedule that reads clearly and is easy to change,
    // rather than one that fires while the user is still reading the form.
    cron: "0 9 * * 1-5",
    prompt: "",
    enabled: true,
    target: { kind: "yarvis", specialist: null },
  };
}

export function jobInputFrom(job: ScheduledJob): ScheduledJobInput {
  return {
    name: job.name,
    description: job.description,
    cron: job.cron,
    prompt: job.prompt,
    enabled: job.enabled,
    target: job.target,
  };
}

/**
 * The list with a just-saved job in it, so opening it before the list is read
 * again doesn't show its old values. That read fills in a new job's run times.
 */
export function withSavedJob(jobs: ScheduledJobStatus[], job: ScheduledJob): ScheduledJobStatus[] {
  if (jobs.some((status) => status.job.id === job.id)) {
    return jobs.map((status) => (status.job.id === job.id ? { ...status, job } : status));
  }
  return [...jobs, { job, nextRunAt: null, cronValid: true, lastRun: null, running: false }];
}

/** How long a finished run took, or null while it is still going. */
export function runDurationMs(run: ScheduledJobRun): number | null {
  if (!run.finishedAt) return null;
  return new Date(run.finishedAt).getTime() - new Date(run.startedAt).getTime();
}

function sameTarget(a: AgentJobTarget, b: AgentJobTarget): boolean {
  if (a.kind === "yarvis") return b.kind === "yarvis" && a.specialist === b.specialist;
  return (
    b.kind === "claude-code" &&
    a.cwd === b.cwd &&
    a.model === b.model &&
    a.permissionMode === b.permissionMode
  );
}

/**
 * Whether the editor holds edits a switch to another job would lose: a draft
 * that differs from what it opened with, the saved job or a blank one. A draft
 * with no baseline counts as edited, so nothing unknown is dropped.
 */
export function jobDraftIsDirty(
  draft: ScheduledJobInput | null,
  baseline: ScheduledJobInput | null,
): boolean {
  if (!draft) return false;
  if (!baseline) return true;
  return !(
    draft.name === baseline.name &&
    draft.description === baseline.description &&
    draft.cron === baseline.cron &&
    draft.prompt === baseline.prompt &&
    draft.enabled === baseline.enabled &&
    sameTarget(draft.target, baseline.target)
  );
}

/**
 * The saved job with the user's later edits on top: each field that differs
 * from `before` keeps its edit, and the rest take what was saved.
 */
export function keepJobEdits(
  current: ScheduledJobInput,
  before: ScheduledJobInput,
  saved: ScheduledJobInput,
): ScheduledJobInput {
  return {
    name: current.name === before.name ? saved.name : current.name,
    description:
      current.description === before.description ? saved.description : current.description,
    cron: current.cron === before.cron ? saved.cron : current.cron,
    prompt: current.prompt === before.prompt ? saved.prompt : current.prompt,
    enabled: current.enabled === before.enabled ? saved.enabled : current.enabled,
    target: sameTarget(current.target, before.target) ? saved.target : current.target,
  };
}

/**
 * Running on its schedule, or a Run now from this page still waiting. The
 * list's `running` only changes when it is read again, after the run.
 */
export function jobIsRunning(
  status: ScheduledJobStatus,
  startedHere: ReadonlySet<string>,
): boolean {
  return status.running || startedHere.has(status.job.id);
}

/** Run now answers only when the run ends, so a job already running would only
 *  answer that it is busy. A job the list doesn't hold yet can't be run. */
export function canRunJobNow(
  status: ScheduledJobStatus | undefined,
  startedHere: ReadonlySet<string>,
): boolean {
  return status !== undefined && !jobIsRunning(status, startedHere);
}

export const CRON_PRESETS: { label: string; cron: string }[] = [
  { label: "Hourly", cron: "0 * * * *" },
  { label: "Weekday mornings", cron: "0 9 * * 1-5" },
  { label: "Daily at 18:00", cron: "0 18 * * *" },
  { label: "Monday mornings", cron: "0 9 * * 1" },
];
