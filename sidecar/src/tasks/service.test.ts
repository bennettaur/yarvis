import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import * as schema from "../db/schema.ts";
import { listEvents } from "../events/service.ts";
import {
  buildTaskBrief,
  completeTask,
  createTask,
  deleteTask,
  getTask,
  listTasks,
  rolloverTasks,
  tasksCompletedBetween,
  updateTask,
} from "./service.ts";

const url = process.env.TEST_DATABASE_URL ?? "postgres://localhost:5432/yarvis_test";
const sql = postgres(url, { max: 1 });
const db = drizzle(sql, { schema });

beforeEach(async () => {
  await sql`TRUNCATE tasks, chat_messages, chat_sessions, events RESTART IDENTITY CASCADE`;
});

afterAll(async () => {
  await sql.end();
});

describe("task service", () => {
  it("creates a task with sensible defaults", async () => {
    const task = await createTask(db, {
      title: "Write the plan",
      scope: "daily",
      targetDate: "2026-05-24",
    });
    expect(task.id).toBeString();
    expect(task.status).toBe("open");
    expect(task.scope).toBe("daily");
    expect(task.targetDate).toBe("2026-05-24");
    expect(task.completedAt).toBeNull();
  });

  it("lists tasks filtered by status, scope, and target date", async () => {
    await createTask(db, { title: "A", scope: "daily", targetDate: "2026-05-24" });
    await createTask(db, { title: "B", scope: "weekly", targetDate: "2026-05-29" });
    const done = await createTask(db, { title: "C", scope: "daily" });
    await completeTask(db, done.id);

    expect((await listTasks(db, { status: "open" })).length).toBe(2);
    expect((await listTasks(db, { scope: "weekly" })).length).toBe(1);
    expect((await listTasks(db, { targetDate: "2026-05-24" })).length).toBe(1);
    expect((await listTasks(db, { status: "done" })).length).toBe(1);
  });

  it("completes a task and stamps completedAt", async () => {
    const task = await createTask(db, { title: "Ship it", scope: "daily" });
    const completed = await completeTask(db, task.id);
    expect(completed?.status).toBe("done");
    expect(completed?.completedAt).not.toBeNull();
  });

  it("returns null when completing a missing task", async () => {
    const missing = await completeTask(db, "00000000-0000-0000-0000-000000000000");
    expect(missing).toBeNull();
  });

  it("deletes a task and removes it from the list", async () => {
    const task = await createTask(db, { title: "Delete me", scope: "daily" });
    const deleted = await deleteTask(db, task.id);
    expect(deleted?.id).toBe(task.id);
    expect((await listTasks(db)).length).toBe(0);
  });

  it("returns null when deleting a missing task", async () => {
    const missing = await deleteTask(db, "00000000-0000-0000-0000-000000000000");
    expect(missing).toBeNull();
  });

  it("deleting a task emits no event", async () => {
    const task = await createTask(db, { title: "Untracked removal", scope: "daily" });
    const before = (await listEvents(db)).length;
    await deleteTask(db, task.id);

    // A deleted task is intentionally left out of the event log, so the delete
    // adds nothing beyond the task.created event from setup.
    expect((await listEvents(db)).length).toBe(before);
  });

  it("reopening a task clears completedAt", async () => {
    const task = await createTask(db, { title: "Redo", scope: "daily" });
    await completeTask(db, task.id);
    const reopened = await updateTask(db, task.id, { status: "open" });
    expect(reopened?.status).toBe("open");
    expect(reopened?.completedAt).toBeNull();
  });

  it("returns only tasks completed within the given window", async () => {
    const inWindow = await createTask(db, { title: "in window", scope: "daily" });
    await completeTask(db, inWindow.id); // completedAt = now
    const open = await createTask(db, { title: "still open", scope: "daily" });
    void open; // never completed, must be excluded

    const now = new Date();
    const from = new Date(now.getTime() - 60_000);
    const to = new Date(now.getTime() + 60_000);
    const within = await tasksCompletedBetween(db, from, to);
    expect(within.length).toBe(1);
    expect(within[0]!.title).toBe("in window");

    // A window entirely in the past excludes the just-completed task.
    const past = await tasksCompletedBetween(
      db,
      new Date(now.getTime() - 120_000),
      new Date(now.getTime() - 60_000),
    );
    expect(past.length).toBe(0);
  });

  it("rolls open tasks from one date to another, leaving done ones", async () => {
    await createTask(db, { title: "carryover", scope: "daily", targetDate: "2026-05-23" });
    const finished = await createTask(db, {
      title: "finished",
      scope: "daily",
      targetDate: "2026-05-23",
    });
    await completeTask(db, finished.id);

    const moved = await rolloverTasks(db, "2026-05-23", "2026-05-24");
    expect(moved.length).toBe(1);
    expect(moved[0]!.title).toBe("carryover");
    expect(moved[0]!.targetDate).toBe("2026-05-24");

    // The completed task stays on its original date.
    expect((await listTasks(db, { targetDate: "2026-05-23" })).length).toBe(1);
  });

  it("emits task.completed when updateTask sets status to done", async () => {
    const task = await createTask(db, { title: "via edit", scope: "daily" });
    await updateTask(db, task.id, { status: "done" });

    const completed = await listEvents(db, { type: "task.completed" });
    expect(completed.length).toBe(1);
    expect((completed[0]!.payload as { taskId: string }).taskId).toBe(task.id);
  });

  it("does not emit task.completed for a non-completion edit or a reopen", async () => {
    const task = await createTask(db, { title: "edit me", scope: "daily" });
    await updateTask(db, task.id, { title: "renamed" });
    await completeTask(db, task.id);
    await updateTask(db, task.id, { status: "open" });

    // Exactly one completion (from completeTask); the rename and reopen emit none.
    const completed = await listEvents(db, { type: "task.completed" });
    expect(completed.length).toBe(1);
  });

  it("reads a single task by id, and null for an unknown one", async () => {
    const task = await createTask(db, { title: "find me", scope: "daily" });

    expect((await getTask(db, task.id))?.title).toBe("find me");
    expect(await getTask(db, "00000000-0000-0000-0000-000000000000")).toBeNull();
  });

  it("logs one rollover event with the count, and none when nothing moved", async () => {
    await createTask(db, { title: "a", scope: "daily", targetDate: "2026-05-23" });
    await createTask(db, { title: "b", scope: "daily", targetDate: "2026-05-23" });
    await rolloverTasks(db, "2026-05-23", "2026-05-24");
    await rolloverTasks(db, "2026-05-23", "2026-05-24");

    const rolled = await listEvents(db, { type: "task.rolled_over" });
    expect(rolled.length).toBe(1);
    expect(rolled[0]!.source).toBe("tasks");
    expect(rolled[0]!.payload).toEqual({
      fromDate: "2026-05-23",
      toDate: "2026-05-24",
      count: 2,
    });
  });

  it("lists daily before weekly, then by date with undated last", async () => {
    await createTask(db, { title: "weekly", scope: "weekly" });
    await createTask(db, { title: "undated", scope: "daily" });
    await createTask(db, { title: "later", scope: "daily", targetDate: "2026-05-25" });
    await createTask(db, { title: "sooner", scope: "daily", targetDate: "2026-05-24" });

    expect((await listTasks(db)).map((t) => t.title)).toEqual([
      "sooner",
      "later",
      "undated",
      "weekly",
    ]);
  });
});

describe("buildTaskBrief", () => {
  const task = {
    title: "Rename the API",
    notes: "Drop the v1 prefix.",
  } as Parameters<typeof buildTaskBrief>[0];

  it("puts the title and notes in the brief", () => {
    const brief = buildTaskBrief(task);

    expect(brief).toContain("# Rename the API");
    expect(brief).toContain("Drop the v1 prefix.");
  });

  it("says so rather than leaving the body blank when a task has no notes", () => {
    expect(buildTaskBrief({ ...task, notes: null })).toContain("_(no notes)_");
  });

  it("keeps the caller's own context alongside the task's", () => {
    const brief = buildTaskBrief(task, "Start with the public routes.");

    expect(brief).toContain("Drop the v1 prefix.");
    expect(brief).toContain("Start with the public routes.");
  });

  it("ignores a blank extra rather than adding an empty section", () => {
    expect(buildTaskBrief(task, "   ")).toBe(buildTaskBrief(task));
  });
});
