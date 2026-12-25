import type { HeadsDownState, ListedWorkStream, Routine } from "./headsDown";
import { showInvisible } from "./hiddenText";
import type { ScheduledJobStatus } from "./scheduledJobs";
import type { ScheduledTask } from "./scheduledTasks";
import { formatRelativeTime } from "./time";
import { splitWorkspaceMentions, type WorkspaceNames } from "./workspaceMentions";

/**
 * One list out of everything that runs without the user: their scheduled jobs,
 * heads-down routines and watches, and what the assistant scheduled in a chat.
 * Each keeps its own store and engine; this only lines them up by next run.
 */

export type AutomationSource =
  | { kind: "job"; status: ScheduledJobStatus }
  | { kind: "routine"; routine: Routine }
  | { kind: "watch"; stream: ListedWorkStream }
  | { kind: "task"; task: ScheduledTask };

export interface AutomationRow {
  key: string;
  /** What it is, in a word or two. */
  label: string;
  title: string;
  on: boolean;
  /** When it can next run, for the order. Null when nothing says when. */
  nextAt: string | null;
  /** The same in words, or why there is no time. */
  next: string;
  /** How it last went. Null when it has nothing to say. */
  result: { text: string; tone: "ok" | "error" | "running" | "plain" } | null;
  source: AutomationSource;
}

const automationKey = (kind: AutomationSource["kind"], id: string) => `${kind}:${id}`;

/** A time as short as it can be while still naming the day: "2:00 AM", "tomorrow 2:00 AM". */
export function formatWhen(iso: string, now = new Date()): string {
  const at = new Date(iso);
  const time = at.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  const tomorrow = new Date(now);
  tomorrow.setDate(tomorrow.getDate() + 1);
  if (at.toDateString() === now.toDateString()) return time;
  if (at.toDateString() === tomorrow.toDateString()) return `tomorrow ${time}`;
  return `${at.toLocaleDateString([], { weekday: "short", month: "short", day: "numeric" })}, ${time}`;
}

type Next = Pick<AutomationRow, "nextAt" | "next">;

const noTime = (next: string): Next => ({ nextAt: null, next });

/** Whether today's passes are used up, so none runs before midnight. */
export function dailyLimitReached(state: HeadsDownState): boolean {
  return state.maxPassesPerDay !== null && state.passesToday >= state.maxPassesPerDay;
}

/** How many watches a pass checks. Mirrors `MAX_WATCHES_PER_PASS` in the server's `watches.rs`. */
const MAX_WATCHES_PER_PASS = 5;

/** The next pass, or why there won't be one. */
function nextPass(state: HeadsDownState, now: Date): Next & { exact: boolean } {
  const { run, lastPass, nextPassAt } = state;
  if (!run) return { ...noTime("when heads down is on"), exact: false };
  if (run.pausedAt) return { ...noTime("when heads down resumes"), exact: false };
  if (dailyLimitReached(state)) {
    const midnight = new Date(now);
    midnight.setHours(24, 0, 0, 0);
    return { nextAt: midnight.toISOString(), next: "", exact: false };
  }
  if (nextPassAt && new Date(nextPassAt) > now)
    return { nextAt: nextPassAt, next: "", exact: true };
  // The server leaves out a next pass that would come after the stop time.
  if (!nextPassAt && lastPass?.finishedAt && run.stopAt) {
    return { ...noTime("not before heads down stops"), exact: false };
  }
  return { nextAt: now.toISOString(), next: "", exact: false };
}

/** When a pass can take on something due at `dueAt`, since only a pass runs it. */
function nextInPass(dueAt: string | null, state: HeadsDownState | null, now: Date): Next {
  const due = dueAt ?? now.toISOString();
  if (!state) return { nextAt: due, next: `due ${formatWhen(due, now)}` };
  const pass = nextPass(state, now);
  if (!pass.nextAt) return pass;
  const waits = new Date(due) > new Date(pass.nextAt);
  const at = waits ? due : pass.nextAt;
  const stopAt = state.run?.stopAt;
  if (stopAt && new Date(at) >= new Date(stopAt)) return noTime("not before heads down stops");
  const when = formatWhen(at, now);
  return { nextAt: at, next: pass.exact && !waits ? when : `after ${when}` };
}

/** Due, but the next pass has no room left for it. */
const waitsForALaterPass = (next: Next, now: Date): Next =>
  next.nextAt
    ? { ...next, next: `after ${formatWhen(next.nextAt, now)}, waiting for a later pass` }
    : next;

/** Why a routine is off: the user's switch, their file, or how it ships. */
export function routineOffReason(r: Routine): string {
  if (r.switchedTo === false) return "you turned it off";
  return r.source === "builtin" ? "ships turned off" : "off in your file";
}

/** Whether a routine is off because Yarvis ships it that way. */
export const shipsOff = (r: Routine) =>
  !r.enabled && r.source === "builtin" && !r.enabledByDefault && r.switchedTo !== false;

function routineNext(
  r: Routine,
  state: HeadsDownState | null,
  maxPerPass: number,
  now: Date,
): Next {
  if (maxPerPass === 0) return noTime("never: routines per pass is 0");
  if (!r.dueAt) return noTime("done");
  const next = nextInPass(r.dueAt, state, now);
  if (!next.nextAt) return next;
  // The server says what holds a routine whether or not it is due.
  if (new Date(r.dueAt) <= now) {
    if (r.heldBy === "working-hours") return noTime("in working hours");
    if (r.heldBy === "night-shift") return noTime("after night shift");
  }
  if (r.queued) return waitsForALaterPass(next, now);
  // `heldBy` only speaks for now, and these hours can start before it is due.
  if (r.nextPass) return next;
  const limits = [
    r.workingHoursOnly && "in working hours",
    r.nightShift === "skip" && "not in night shift",
  ].filter(Boolean);
  return { ...next, next: [next.next, ...limits].join(", ") };
}

/** The due watches past the ones the next pass has room for. It takes those waiting longest. */
function watchesPastLimit(
  watches: readonly ListedWorkStream[],
  state: HeadsDownState | null,
  now: Date,
): Set<string> {
  const pass = state && nextPass(state, now).nextAt;
  if (!pass) return new Set();
  const at = new Date(pass).getTime();
  // One never checked has no time and goes first.
  const wake = (w: ListedWorkStream) => (w.wakeAt ? new Date(w.wakeAt).getTime() : 0);
  const due = watches
    .filter(
      (w) => !w.pausedAt && wake(w) <= at && (!w.expiresAt || new Date(w.expiresAt).getTime() > at),
    )
    .sort((a, b) => wake(a) - wake(b) || a.createdAt.localeCompare(b.createdAt));
  return new Set(due.slice(MAX_WATCHES_PER_PASS).map((w) => w.id));
}

function watchNext(
  stream: ListedWorkStream,
  state: HeadsDownState | null,
  pastLimit: boolean,
  now: Date,
): Next {
  const next = nextInPass(stream.wakeAt, state, now);
  if (next.nextAt && stream.expiresAt && new Date(next.nextAt) >= new Date(stream.expiresAt)) {
    return noTime("ends before its next check");
  }
  return pastLimit ? waitsForALaterPass(next, now) : next;
}

function jobRow(status: ScheduledJobStatus, running: boolean, now: Date): AutomationRow {
  const { job, lastRun, nextRunAt } = status;
  const ago = formatRelativeTime(lastRun?.finishedAt ?? lastRun?.startedAt);
  return {
    key: automationKey("job", job.id),
    label: job.target.kind === "claude-code" ? "Job, Claude Code" : "Job, Yarvis",
    title: job.name,
    on: job.enabled,
    nextAt: nextRunAt,
    next: !status.cronValid
      ? "schedule not understood"
      : nextRunAt
        ? formatWhen(nextRunAt, now)
        : "no further runs",
    result: running
      ? { text: "running", tone: "running" }
      : lastRun && lastRun.status !== "running"
        ? lastRun.status === "ok"
          ? { text: `ok ${ago}`, tone: "ok" }
          : { text: `failed ${ago}`, tone: "error" }
        : null,
    source: { kind: "job", status },
  };
}

function routineRow(
  routine: Routine,
  state: HeadsDownState | null,
  maxPerPass: number,
  now: Date,
): AutomationRow {
  return {
    key: automationKey("routine", routine.name),
    label: "Routine",
    title: routine.name,
    on: routine.enabled,
    ...routineNext(routine, state, maxPerPass, now),
    result:
      routine.heldBy === "retry"
        ? { text: "didn't finish", tone: "error" }
        : routine.lastDoneAt
          ? { text: `done ${formatRelativeTime(routine.lastDoneAt)}`, tone: "ok" }
          : null,
    source: { kind: "routine", routine },
  };
}

function watchRow(
  stream: ListedWorkStream,
  state: HeadsDownState | null,
  pastLimit: boolean,
  names: WorkspaceNames,
  now: Date,
): AutomationRow {
  // A pass writes what its last check saw here, naming workspaces by id.
  const finding = splitWorkspaceMentions(showInvisible(stream.waitingOn ?? ""), names)
    .map((part) => (typeof part === "string" ? part : part.name))
    .join("");
  return {
    key: automationKey("watch", stream.id),
    label: "Watch",
    title: showInvisible(stream.title),
    on: stream.pausedAt === null,
    ...watchNext(stream, state, pastLimit, now),
    result: finding ? { text: finding, tone: "plain" } : null,
    source: { kind: "watch", stream },
  };
}

function taskRow(task: ScheduledTask, state: HeadsDownState | null, now: Date): AutomationRow {
  const own: Next = {
    nextAt: task.dueAt,
    next: new Date(task.dueAt) <= now ? "due now" : formatWhen(task.dueAt, now),
  };
  return {
    key: automationKey("task", task.id),
    label: task.wakesPass ? "Wake-up" : "Chat task",
    title: showInvisible(task.title),
    on: true,
    ...(task.wakesPass ? nextInPass(task.dueAt, state, now) : own),
    result: null,
    source: { kind: "task", task },
  };
}

/** What an off row says in place of a time. Only a routine can be off for more than one reason. */
const offReason = ({ source }: AutomationRow) =>
  source.kind === "routine" ? routineOffReason(source.routine) : "";

/** Whether this row can only run inside a heads-down pass. */
export function needsPass({ source }: AutomationRow): boolean {
  return (
    source.kind === "routine" ||
    source.kind === "watch" ||
    (source.kind === "task" && source.task.wakesPass)
  );
}

/** Soonest first, then what has no time, then by name. */
export function buildAutomations(
  input: {
    jobs: readonly ScheduledJobStatus[];
    jobIsRunning: (status: ScheduledJobStatus) => boolean;
    routines: readonly Routine[];
    maxRoutinesPerPass: number;
    streams: readonly ListedWorkStream[];
    tasks: readonly ScheduledTask[];
    workspaceNames: WorkspaceNames;
    /** Null when it couldn't be read; a routine then shows only when it is due. */
    headsDown: HeadsDownState | null;
  },
  now = new Date(),
): AutomationRow[] {
  const { headsDown, workspaceNames } = input;
  const watches = input.streams.filter((s) => s.kind === "watch");
  const pastLimit = watchesPastLimit(watches, headsDown, now);
  const rows = [
    ...input.jobs.map((s) => jobRow(s, input.jobIsRunning(s), now)),
    ...input.routines.map((r) => routineRow(r, headsDown, input.maxRoutinesPerPass, now)),
    ...watches.map((s) => watchRow(s, headsDown, pastLimit.has(s.id), workspaceNames, now)),
    ...input.tasks.map((t) => taskRow(t, headsDown, now)),
  ].map((row) => (row.on ? row : { ...row, ...noTime(offReason(row)) }));
  const time = (row: AutomationRow) =>
    row.nextAt ? new Date(row.nextAt).getTime() : Number.POSITIVE_INFINITY;
  return rows.sort((a, b) => {
    const [first, second] = [time(a), time(b)];
    return first === second ? a.title.localeCompare(b.title) : first - second;
  });
}
