import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import postgres from "postgres";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";

const url = process.env.TEST_DATABASE_URL ?? "postgres://localhost:5432/yarvis_test";
const sql = postgres(url, { max: 1 });

const config: Config = {
  port: 0,
  token: "test-token",
  tokenGenerated: false,
  attentionToken: "test-attention-token",
  mcpToken: "test-mcp-token",
  allowedOrigins: null,
  databaseUrl: url,
  workspacesRoot: "/tmp/yarvis-test-workspaces",
  secrets: {},
  customProviderSecrets: {},
  mcpSecrets: {},
  embeddingsSecrets: { headers: {} },
  telegram: { allowedChatIds: [], otpWindowMinutes: 120 },
};
const app = createApp(config);
const auth = { Authorization: "Bearer test-token" };
const jsonAuth = { ...auth, "Content-Type": "application/json" };

beforeEach(async () => {
  await sql`TRUNCATE tasks, events, chat_messages, chat_sessions RESTART IDENTITY CASCADE`;
});

afterAll(async () => {
  await sql.end();
});

describe("task routes", () => {
  it("requires authentication", async () => {
    const res = await app.request("/api/tasks");
    expect(res.status).toBe(401);
  });

  it("creates and lists tasks", async () => {
    const create = await app.request("/api/tasks", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "X", scope: "daily", targetDate: "2026-05-24" }),
    });
    expect(create.status).toBe(201);

    const list = await app.request("/api/tasks?status=open", { headers: auth });
    const tasks = (await list.json()) as unknown[];
    expect(tasks.length).toBe(1);
  });

  it("rejects an invalid create body", async () => {
    const res = await app.request("/api/tasks", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ scope: "daily" }), // missing title
    });
    expect(res.status).toBe(400);
  });

  it("completes a task", async () => {
    const create = await app.request("/api/tasks", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "done me", scope: "daily" }),
    });
    const task = (await create.json()) as { id: string };

    const complete = await app.request(`/api/tasks/${task.id}/complete`, {
      method: "POST",
      headers: auth,
    });
    expect(complete.status).toBe(200);
    expect(((await complete.json()) as { status: string }).status).toBe("done");
  });

  it("deletes a task", async () => {
    const create = await app.request("/api/tasks", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "delete me", scope: "daily" }),
    });
    const task = (await create.json()) as { id: string };

    const del = await app.request(`/api/tasks/${task.id}`, { method: "DELETE", headers: auth });
    expect(del.status).toBe(200);

    const list = await app.request("/api/tasks", { headers: auth });
    expect(((await list.json()) as unknown[]).length).toBe(0);
  });

  it("returns 404 when deleting a missing task", async () => {
    const res = await app.request("/api/tasks/00000000-0000-0000-0000-000000000000", {
      method: "DELETE",
      headers: auth,
    });
    expect(res.status).toBe(404);
  });

  it("rolls tasks over to a new date", async () => {
    await app.request("/api/tasks", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "carry", scope: "daily", targetDate: "2026-05-23" }),
    });
    const res = await app.request("/api/tasks/rollover", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ fromDate: "2026-05-23", toDate: "2026-05-24" }),
    });
    expect(((await res.json()) as { moved: number }).moved).toBe(1);
  });

  async function send(method: string, path: string, body?: unknown) {
    const res = await app.request(path, {
      method,
      headers: jsonAuth,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return { status: res.status, body: (await res.json()) as Record<string, unknown> };
  }

  it("creates a task with defaults and echoes every column", async () => {
    const { status, body } = await send("POST", "/api/tasks", {
      title: "Plan",
      scope: "weekly",
      targetDate: "2026-05-29",
      notes: "n",
    });
    expect(status).toBe(201);
    expect(body).toMatchObject({
      title: "Plan",
      status: "open",
      scope: "weekly",
      targetDate: "2026-05-29",
      notes: "n",
      sourceSessionId: null,
      workspaceId: null,
      projectId: null,
      completedAt: null,
    });
    expect(typeof body.createdAt).toBe("string");
  });

  it("rejects bad create bodies", async () => {
    for (const bad of [
      { title: "", scope: "daily" },
      { title: "x", scope: "monthly" },
      { title: "x", scope: "daily", targetDate: "05/24/2026" },
      { title: "x", scope: "daily", sourceSessionId: "nope" },
      { title: 5, scope: "daily" },
    ]) {
      expect((await send("POST", "/api/tasks", bad)).status).toBe(400);
    }
    const res = await app.request("/api/tasks", { method: "POST", headers: jsonAuth, body: "{" });
    expect(res.status).toBe(400);
  });

  it("filters the list by scope and target date, and rejects bad filters", async () => {
    await send("POST", "/api/tasks", { title: "A", scope: "daily", targetDate: "2026-05-24" });
    await send("POST", "/api/tasks", { title: "B", scope: "weekly", targetDate: "2026-05-29" });
    const titles = async (query: string) =>
      ((await send("GET", `/api/tasks${query}`)).body as unknown as { title: string }[]).map(
        (t) => t.title,
      );
    expect(await titles("?scope=weekly")).toEqual(["B"]);
    expect(await titles("?targetDate=2026-05-24")).toEqual(["A"]);
    // Daily sorts before weekly.
    expect(await titles("")).toEqual(["A", "B"]);
    for (const bad of ["?status=maybe", "?scope=monthly", "?targetDate=tomorrow", "?status="]) {
      expect((await app.request(`/api/tasks${bad}`, { headers: auth })).status).toBe(400);
    }
  });

  it("patches a task, clearing fields with null and stamping completion", async () => {
    const created = await send("POST", "/api/tasks", {
      title: "Edit",
      scope: "daily",
      targetDate: "2026-05-24",
      notes: "old",
    });
    const id = created.body.id as string;

    const renamed = await send("PATCH", `/api/tasks/${id}`, {
      title: "Edited",
      scope: "weekly",
      targetDate: null,
      notes: null,
    });
    expect(renamed.status).toBe(200);
    expect(renamed.body).toMatchObject({
      title: "Edited",
      scope: "weekly",
      targetDate: null,
      notes: null,
      status: "open",
    });

    const done = await send("PATCH", `/api/tasks/${id}`, { status: "done" });
    expect(done.body.status).toBe("done");
    expect(typeof done.body.completedAt).toBe("string");
    // A field left out of the patch is left alone.
    expect(done.body.title).toBe("Edited");

    const reopened = await send("PATCH", `/api/tasks/${id}`, { status: "open" });
    expect(reopened.body.completedAt).toBeNull();
  });

  it("rejects a bad patch and 404s a missing task", async () => {
    const missing = "00000000-0000-0000-0000-000000000000";
    expect((await send("PATCH", `/api/tasks/${missing}`, { title: "x" })).status).toBe(404);
    expect((await send("PATCH", `/api/tasks/${missing}`, { title: "" })).status).toBe(400);
    expect((await send("PATCH", `/api/tasks/${missing}`, { status: "later" })).status).toBe(400);
    expect((await send("PATCH", `/api/tasks/${missing}`, { targetDate: "x" })).status).toBe(400);
  });

  it("answers 404 when completing a missing task", async () => {
    const res = await send("POST", "/api/tasks/00000000-0000-0000-0000-000000000000/complete");
    expect(res.status).toBe(404);
    expect(res.body).toEqual({ error: "not found" });
  });

  it("returns the deleted task", async () => {
    const created = await send("POST", "/api/tasks", { title: "gone", scope: "daily" });
    const deleted = await send("DELETE", `/api/tasks/${created.body.id}`);
    expect(deleted.status).toBe(200);
    expect(deleted.body.title).toBe("gone");
  });

  it("rolls over only open tasks and returns them", async () => {
    const open = await send("POST", "/api/tasks", {
      title: "open",
      scope: "daily",
      targetDate: "2026-05-23",
    });
    const finished = await send("POST", "/api/tasks", {
      title: "finished",
      scope: "daily",
      targetDate: "2026-05-23",
    });
    await send("POST", `/api/tasks/${finished.body.id}/complete`);
    const res = await send("POST", "/api/tasks/rollover", {
      fromDate: "2026-05-23",
      toDate: "2026-05-24",
    });
    expect(res.status).toBe(200);
    expect(res.body.moved).toBe(1);
    const moved = res.body.tasks as { id: string; targetDate: string }[];
    expect(moved.map((t) => t.id)).toEqual([open.body.id as string]);
    expect(moved[0]!.targetDate).toBe("2026-05-24");
    expect((await send("POST", "/api/tasks/rollover", { fromDate: "2026-05-23" })).status).toBe(
      400,
    );
  });

  it("logs a creation event", async () => {
    await sql`TRUNCATE events`;
    await send("POST", "/api/tasks", { title: "logged", scope: "daily" });
    const rows = await sql`SELECT type, source FROM events`;
    expect(rows.map((r) => [r.type, r.source])).toEqual([["task.created", "tasks"]]);
  });
});
