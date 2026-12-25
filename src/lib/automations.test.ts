import { describe, expect, it } from "bun:test";
import { buildAutomations, formatWhen } from "./automations";
import type { HeadsDownState, ListedWorkStream, Routine } from "./headsDown";
import type { ScheduledJobStatus } from "./scheduledJobs";
import type { ScheduledTask } from "./scheduledTasks";

const NOW = new Date(2026, 11, 7, 22, 0);
/** `hours` from now. */
const at = (hours: number) => new Date(NOW.getTime() + hours * 3_600_000).toISOString();

const job = (name: string, over: Partial<ScheduledJobStatus> = {}, enabled = true) =>
  ({
    job: { id: name, name, description: null, enabled, target: { kind: "yarvis" } },
    nextRunAt: at(3),
    cronValid: true,
    lastRun: null,
    running: false,
    ...over,
  }) as ScheduledJobStatus;

const routine = (over: Partial<Routine> = {}) =>
  ({
    name: "inbox",
    enabled: true,
    workingHoursOnly: false,
    nightShift: "run",
    lastDoneAt: null,
    nextPass: false,
    queued: false,
    dueAt: at(-1),
    heldBy: null,
    ...over,
  }) as Routine;

const watch = (over: Partial<ListedWorkStream> = {}) =>
  ({
    id: "w1",
    kind: "watch",
    title: "Release is out",
    pausedAt: null,
    wakeAt: null,
    expiresAt: null,
    waitingOn: null,
    ...over,
  }) as ListedWorkStream;

const task = (over: Partial<ScheduledTask> = {}) =>
  ({ id: "t1", title: "Check CI", dueAt: at(1), wakesPass: false, ...over }) as ScheduledTask;

const headsDown = (over: Partial<HeadsDownState> = {}, run: object | null = {}) =>
  ({
    run: run && { pausedAt: null, stopAt: null, ...run },
    lastPass: null,
    nextPassAt: at(2),
    passesToday: 0,
    maxPassesPerDay: null,
    ...over,
  }) as HeadsDownState;

type Input = Parameters<typeof buildAutomations>[0];
const build = (over: Partial<Input>) =>
  buildAutomations(
    {
      jobs: [],
      jobIsRunning: (s) => s.running,
      routines: [],
      maxRoutinesPerPass: 2,
      streams: [],
      tasks: [],
      workspaceNames: new Map(),
      headsDown: headsDown(),
      ...over,
    },
    NOW,
  );
const nextOf = (over: Partial<Input>) => build(over)[0]?.next;

describe("buildAutomations", () => {
  it("puts everything in one list, soonest first and what has no time last", () => {
    const rows = build({
      jobs: [job("sweep"), job("broken", { nextRunAt: null, cronValid: false })],
      routines: [routine({ nextPass: true })],
      streams: [watch({ wakeAt: at(5) }), watch({ id: "s1", kind: "work", title: "A ticket" })],
      tasks: [task()],
    });
    expect(rows.map((r) => [r.label, r.title])).toEqual([
      ["Chat task", "Check CI"],
      ["Routine", "inbox"],
      ["Job, Yarvis", "sweep"],
      ["Watch", "Release is out"],
      ["Job, Yarvis", "broken"],
    ]);
    expect(rows[4]?.next).toBe("schedule not understood");
  });

  it("runs what heads down does at the next pass, or the first one after it is due", () => {
    expect(nextOf({ routines: [routine({ nextPass: true })] })).toBe("tomorrow 12:00 AM");
    expect(nextOf({ streams: [watch()] })).toBe("tomorrow 12:00 AM");
    expect(nextOf({ streams: [watch({ wakeAt: at(4) })] })).toBe("after tomorrow 2:00 AM");
    // The server brings the next pass forward to a wake-up, so the two agree.
    const woken = headsDown({ nextPassAt: at(1) });
    const wakeUp = task({ wakesPass: true });
    expect(nextOf({ tasks: [wakeUp], headsDown: woken })).toBe("11:00 PM");
    // A chat task has its own runner, so heads down being off doesn't matter.
    expect(nextOf({ tasks: [task()], headsDown: headsDown({}, null) })).toBe("11:00 PM");
  });

  it("gives no time when no pass can run, and says why", () => {
    const streams = [watch()];
    expect(build({ streams, headsDown: headsDown({}, null) })[0]).toMatchObject({
      nextAt: null,
      next: "when heads down is on",
    });
    expect(nextOf({ streams, headsDown: headsDown({}, { pausedAt: at(-1) }) })).toBe(
      "when heads down resumes",
    );
    const stops = "not before heads down stops";
    expect(nextOf({ streams, headsDown: headsDown({}, { stopAt: at(1) }) })).toBe(stops);
    const ended = { nextPassAt: null, lastPass: { finishedAt: at(-1) } } as never;
    expect(nextOf({ streams, headsDown: headsDown(ended, { stopAt: at(1) }) })).toBe(stops);
    expect(nextOf({ routines: [routine()], maxRoutinesPerPass: 0 })).toBe(
      "never: routines per pass is 0",
    );
  });

  it("waits for midnight once the day's passes are used up", () => {
    const used = headsDown({ nextPassAt: at(0.5), passesToday: 3, maxPassesPerDay: 3 });
    expect(nextOf({ streams: [watch()], headsDown: used })).toBe("after tomorrow 12:00 AM");
  });

  it("says what else holds a routine back", () => {
    const next = (over: Partial<Routine>) => nextOf({ routines: [routine(over)] });
    expect(next({ heldBy: "working-hours" })).toBe("in working hours");
    expect(next({ heldBy: "night-shift" })).toBe("after night shift");
    // Held now, but not due until later, when the hours may differ.
    expect(next({ heldBy: "working-hours", dueAt: at(16) })).toBe("after tomorrow 2:00 PM");
    expect(next({ queued: true })).toBe("after tomorrow 12:00 AM, waiting for a later pass");
    expect(next({ dueAt: at(4), workingHoursOnly: true })).toBe(
      "after tomorrow 2:00 AM, in working hours",
    );
    expect(next({ dueAt: at(4), nightShift: "skip" })).toContain("not in night shift");
    expect(next({ dueAt: null })).toBe("done");
    expect(build({ routines: [routine({ heldBy: "retry", dueAt: at(4) })] })[0]?.result?.text).toBe(
      "didn't finish",
    );
  });

  it("gives the next pass only the watches it has room for, longest waiting first", () => {
    const streams = [1, 2, 3, 4, 5, 6].map((n) =>
      watch({ id: `w${n}`, title: `watch ${n}`, wakeAt: at(-n), createdAt: at(-n) }),
    );
    // Neither takes a slot: one is paused, the other over before the pass.
    streams.push(watch({ id: "p", title: "paused", pausedAt: at(-1) }));
    streams.push(watch({ id: "e", title: "expired", expiresAt: at(1) }));
    const next = new Map(build({ streams }).map((r) => [r.title, r.next]));
    expect(next.get("watch 1")).toBe("after tomorrow 12:00 AM, waiting for a later pass");
    for (const n of [2, 3, 4, 5, 6]) expect(next.get(`watch ${n}`)).toBe("tomorrow 12:00 AM");
  });

  it("says who turned a routine off", () => {
    const off = (over: Partial<Routine>) =>
      nextOf({ routines: [routine({ enabled: false, dueAt: null, switchedTo: null, ...over })] });
    expect(off({ source: "user", switchedTo: false })).toBe("you turned it off");
    expect(off({ source: "user" })).toBe("off in your file");
    expect(off({ source: "builtin" })).toBe("ships turned off");
  });

  it("tells a Claude Code job from a Yarvis one", () => {
    const claude = job("audit");
    claude.job.target = { kind: "claude-code", cwd: "/tmp", model: null, permissionMode: null };
    expect(build({ jobs: [claude] })[0]?.label).toBe("Job, Claude Code");
  });

  it("names the workspaces a finding mentions by id", () => {
    const id = "11111111-1111-1111-1111-111111111111";
    const rows = build({
      streams: [watch({ waitingOn: `Still building ${id}` })],
      workspaceNames: new Map([[id, "Billing"]]),
    });
    expect(rows[0]?.result?.text).toBe("Still building Billing");
  });

  it("says when a watch ends before it is checked again", () => {
    expect(nextOf({ streams: [watch({ wakeAt: at(4), expiresAt: at(3) })] })).toBe(
      "ends before its next check",
    );
  });

  it("falls back to when it is due while heads down can't be read", () => {
    expect(nextOf({ streams: [watch({ wakeAt: at(1) })], headsDown: null })).toBe("due 11:00 PM");
  });

  it("writes out characters a model could hide in a title", () => {
    const hidden = String.fromCodePoint(0x202e);
    expect(build({ tasks: [task({ title: `Check${hidden}CI` })] })[0]?.title).toContain("U+202E");
  });

  it("counts a paused job or watch as off", () => {
    const rows = build({ jobs: [job("a", {}, false)], streams: [watch({ pausedAt: at(-1) })] });
    expect(rows.map((r) => r.on)).toEqual([false, false]);
  });
});

it("names the day only when it isn't today", () => {
  expect(formatWhen(at(1), NOW)).toBe("11:00 PM");
  expect(formatWhen(at(3), NOW)).toBe("tomorrow 1:00 AM");
  expect(formatWhen(at(50), NOW)).toContain("Dec 10");
});
