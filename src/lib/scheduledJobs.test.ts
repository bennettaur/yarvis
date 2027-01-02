import { describe, expect, it } from "bun:test";
import {
  canRunJobNow,
  emptyJobInput,
  jobDraftIsDirty,
  jobInputFrom,
  jobIsRunning,
  keepJobEdits,
  runDurationMs,
  type ScheduledJob,
  type ScheduledJobRun,
  type ScheduledJobStatus,
  withSavedJob,
} from "./scheduledJobs";

const job: ScheduledJob = {
  id: "11111111-1111-1111-1111-111111111111",
  name: "Morning sweep",
  description: null,
  cron: "0 9 * * 1-5",
  prompt: "summarize what is waiting for me",
  enabled: true,
  target: { kind: "yarvis", specialist: "planner" },
  createdAt: "2026-09-01T09:00:00.000Z",
  updatedAt: "2026-09-01T09:00:00.000Z",
};

const run = (over: Partial<ScheduledJobRun> = {}): ScheduledJobRun => ({
  id: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
  jobId: job.id,
  trigger: "schedule",
  status: "ok",
  output: "done",
  error: null,
  startedAt: "2026-09-21T09:00:00.000Z",
  finishedAt: "2026-09-21T09:00:12.000Z",
  ...over,
});

describe("editing a job", () => {
  it("carries a saved job's fields into the form", () => {
    expect(jobInputFrom(job)).toEqual({
      name: job.name,
      description: null,
      cron: job.cron,
      prompt: job.prompt,
      enabled: job.enabled,
      target: job.target,
    });
  });

  it("starts a new job on the in-app agent, enabled, with nothing to say yet", () => {
    const blank = emptyJobInput();
    expect(blank.target).toEqual({ kind: "yarvis", specialist: null });
    expect(blank.prompt).toBe("");
    expect(blank.enabled).toBe(true);
  });
});

describe("how long a run took", () => {
  it("measures a finished run", () => {
    expect(runDurationMs(run())).toBe(12_000);
  });

  it("has no duration while the run is still going", () => {
    expect(runDurationMs(run({ finishedAt: null, status: "running" }))).toBeNull();
  });
});

const status = (over: Partial<ScheduledJobStatus> = {}): ScheduledJobStatus => ({
  job: { ...job, id: "j1", description: "What is waiting this morning" },
  nextRunAt: null,
  cronValid: true,
  lastRun: null,
  running: false,
  ...over,
});

describe("unsaved edits", () => {
  const saved = jobInputFrom(job);

  it("counts only a draft that differs from what it opened with", () => {
    expect(jobDraftIsDirty(null, saved)).toBe(false);
    expect(jobDraftIsDirty(saved, saved)).toBe(false);
    const edited = { ...saved, prompt: `${saved.prompt} again` };
    expect(jobDraftIsDirty(edited, saved)).toBe(true);
    // Typing and then undoing it leaves nothing to lose.
    expect(jobDraftIsDirty({ ...edited, prompt: saved.prompt }, saved)).toBe(false);
  });

  it("notices a change to any field", () => {
    const changes: Partial<typeof saved>[] = [
      { name: "x" },
      { description: "x" },
      { cron: "0 * * * *" },
      { enabled: false },
      { target: { kind: "yarvis", specialist: null } },
      { target: { kind: "claude-code", cwd: "", model: null, permissionMode: null } },
    ];
    for (const change of changes) {
      expect(jobDraftIsDirty({ ...saved, ...change }, saved)).toBe(true);
    }
    const claude = { kind: "claude-code", cwd: "/a", model: null, permissionMode: null } as const;
    const baseline = { ...saved, target: claude };
    for (const change of [{ cwd: "/b" }, { model: "opus" }, { permissionMode: "plan" as const }]) {
      expect(jobDraftIsDirty({ ...saved, target: { ...claude, ...change } }, baseline)).toBe(true);
    }
    expect(jobDraftIsDirty({ ...saved, target: { ...claude } }, baseline)).toBe(false);
  });

  it("leaves a blank new job clean until it is typed in", () => {
    expect(jobDraftIsDirty(emptyJobInput(), emptyJobInput())).toBe(false);
    expect(jobDraftIsDirty({ ...emptyJobInput(), name: "Sweep" }, emptyJobInput())).toBe(true);
  });

  it("counts a draft with no baseline as edited", () => {
    expect(jobDraftIsDirty(emptyJobInput(), null)).toBe(true);
  });
});

describe("edits typed while a save runs", () => {
  const before = jobInputFrom(job);
  const edits: typeof before = {
    name: "edited",
    description: "edited",
    cron: "0 1 * * *",
    prompt: "edited",
    enabled: !before.enabled,
    target: { kind: "claude-code", cwd: "/edited", model: null, permissionMode: "plan" },
  };
  const saved: typeof before = {
    name: "saved",
    description: "saved",
    cron: "0 2 * * *",
    prompt: "saved",
    enabled: before.enabled,
    target: { kind: "claude-code", cwd: "/saved", model: null, permissionMode: null },
  };

  it("takes what was saved where nothing was typed", () => {
    expect(keepJobEdits(before, before, saved)).toEqual(saved);
  });

  it("keeps an edit to one field and takes the rest from the save", () => {
    for (const key of Object.keys(edits) as (keyof typeof edits)[]) {
      const current = { ...before, [key]: edits[key] };
      expect(keepJobEdits(current, before, saved)).toEqual({ ...saved, [key]: edits[key] });
    }
  });
});

describe("Run now", () => {
  it("waits for a run already going", () => {
    const none = new Set<string>();
    const here = new Set(["j1"]);
    expect(jobIsRunning(status(), none)).toBe(false);
    expect(jobIsRunning(status(), here)).toBe(true);
    expect(canRunJobNow(status(), none)).toBe(true);
    expect(canRunJobNow(status(), here)).toBe(false);
    expect(canRunJobNow(status({ running: true }), none)).toBe(false);
    expect(canRunJobNow(undefined, none)).toBe(false);
  });
});

describe("withSavedJob", () => {
  const listed: ScheduledJobStatus = {
    job,
    nextRunAt: "2026-09-02T09:00:00.000Z",
    cronValid: true,
    lastRun: run(),
    running: true,
  };

  it("replaces the listed copy and keeps what the server said about its runs", () => {
    const saved = { ...job, name: "Evening sweep" };
    expect(withSavedJob([listed], saved)).toEqual([{ ...listed, job: saved }]);
  });

  it("adds a new job", () => {
    const saved = { ...job, id: "22222222-2222-2222-2222-222222222222" };
    expect(withSavedJob([listed], saved).map((status) => status.job)).toEqual([job, saved]);
  });
});
