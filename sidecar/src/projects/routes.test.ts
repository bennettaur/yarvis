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
  // job_runs too: the scheduler tests claim leases, and "everything is due"
  // below is only true against a clean table.
  await sql`TRUNCATE projects, agent_todos, tasks, events, job_runs RESTART IDENTITY CASCADE`;
});

afterAll(async () => {
  await sql.end();
});

async function createProject(name: string): Promise<{ id: string }> {
  const res = await app.request("/api/projects", {
    method: "POST",
    headers: jsonAuth,
    body: JSON.stringify({ name }),
  });
  return (await res.json()) as { id: string };
}

describe("project routes", () => {
  it("creates, reads back with items, and lists", async () => {
    const project = await createProject("Events");
    const item = await app.request(`/api/projects/${project.id}/items`, {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        kind: "jira",
        externalKey: "PROJ-1",
        title: "the job",
        priority: "high",
      }),
    });
    expect(item.status).toBe(201);

    const overview = (await (
      await app.request(`/api/projects/${project.id}`, { headers: auth })
    ).json()) as { project: { name: string }; items: { externalKey: string }[] };
    expect(overview.project.name).toBe("Events");
    expect(overview.items[0]!.externalKey).toBe("PROJ-1");

    const list = (await (
      await app.request("/api/projects", { headers: auth })
    ).json()) as unknown[];
    expect(list.length).toBe(1);
  });

  it("answers 200 rather than a conflict when the name already exists", async () => {
    await createProject("Events");
    const again = await app.request("/api/projects", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "events" }),
    });
    expect(again.status).toBe(200);
  });

  it("rejects an unknown status filter", async () => {
    const res = await app.request("/api/projects?status=nonsense", { headers: auth });
    expect(res.status).toBe(400);
  });

  it("404s an unknown project", async () => {
    const res = await app.request("/api/projects/00000000-0000-4000-8000-000000000000", {
      headers: auth,
    });
    expect(res.status).toBe(404);
  });

  it("requires authentication", async () => {
    expect((await app.request("/api/projects")).status).toBe(401);
  });
  async function send(method: string, path: string, body?: unknown) {
    const res = await app.request(path, {
      method,
      headers: jsonAuth,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return { status: res.status, body: (await res.json()) as Record<string, unknown> };
  }

  const MISSING = "00000000-0000-4000-8000-000000000000";

  it("creates a project with 201 and echoes every column", async () => {
    const repoId = "11111111-1111-4111-8111-111111111111";
    const { status, body } = await send("POST", "/api/projects", {
      name: "  Calendar  ",
      summary: "s",
      focus: "f",
      repoIds: [repoId],
    });
    expect(status).toBe(201);
    expect(body).toMatchObject({
      name: "Calendar",
      status: "active",
      summary: "s",
      focus: "f",
      repoIds: [repoId],
    });
    expect(typeof body.createdAt).toBe("string");
    expect(typeof body.updatedAt).toBe("string");
  });

  it("fills gaps on a repeated create without overwriting, answering 200", async () => {
    await send("POST", "/api/projects", { name: "Calendar", focus: "keep" });
    const again = await send("POST", "/api/projects", {
      name: "calendar",
      summary: "new summary",
      focus: "replaced?",
    });
    expect(again.status).toBe(200);
    expect(again.body).toMatchObject({ name: "Calendar", summary: "new summary", focus: "keep" });
    // Filling a gap is an update, so it is logged as one.
    const types = (await sql`SELECT type FROM events ORDER BY occurred_at`).map((r) => r.type);
    expect(types).toEqual(["project.created", "project.updated"]);
  });

  it("rejects bad create bodies", async () => {
    for (const bad of [
      {},
      { name: "" },
      { name: "x".repeat(121) },
      { name: "x", summary: "y".repeat(2001) },
      { name: "x", focus: "y".repeat(501) },
      { name: "x", repoIds: ["nope"] },
      { name: "x", repoIds: "nope" },
      { name: 5 },
    ]) {
      expect((await send("POST", "/api/projects", bad)).status).toBe(400);
    }
    const res = await app.request("/api/projects", {
      method: "POST",
      headers: jsonAuth,
      body: "{",
    });
    expect(res.status).toBe(400);
    // Exactly at the limits is fine.
    const ok = await send("POST", "/api/projects", {
      name: "n".repeat(120),
      summary: "y".repeat(2000),
      focus: "z".repeat(500),
    });
    expect(ok.status).toBe(201);
  });

  it("lists by status, most recently updated first", async () => {
    const a = await send("POST", "/api/projects", { name: "A" });
    await send("POST", "/api/projects", { name: "B" });
    await send("PATCH", `/api/projects/${a.body.id}`, { status: "paused" });
    const names = async (query: string) =>
      ((await send("GET", `/api/projects${query}`)).body as unknown as { name: string }[]).map(
        (p) => p.name,
      );
    expect(await names("")).toEqual(["A", "B"]);
    expect(await names("?status=active")).toEqual(["B"]);
    expect(await names("?status=paused")).toEqual(["A"]);
    // An empty status is no filter.
    expect(await names("?status=")).toEqual(["A", "B"]);
  });

  it("404s a project id that is not a uuid", async () => {
    expect((await send("GET", "/api/projects/nope")).status).toBe(404);
    expect((await send("PATCH", "/api/projects/nope", { name: "x" })).status).toBe(404);
    expect(
      (await send("POST", "/api/projects/nope/items", { kind: "note", title: "x" })).status,
    ).toBe(404);
  });

  it("patches a project, clearing fields with null, and logs which fields", async () => {
    const created = await send("POST", "/api/projects", { name: "Old", summary: "s", focus: "f" });
    const id = created.body.id as string;
    const patched = await send("PATCH", `/api/projects/${id}`, {
      repoIds: [],
      summary: null,
      status: "shipped",
      name: " New ",
    });
    expect(patched.status).toBe(200);
    expect(patched.body).toMatchObject({
      name: "New",
      status: "shipped",
      summary: null,
      focus: "f",
      repoIds: [],
    });
    const events = await sql`SELECT payload FROM events WHERE type = 'project.updated'`;
    expect(events.length).toBe(1);
    expect(events[0]!.payload).toEqual({
      projectId: id,
      name: "New",
      fields: ["name", "status", "summary", "repoIds"],
    });
  });

  it("rejects a bad project patch before looking the project up", async () => {
    expect((await send("PATCH", `/api/projects/${MISSING}`, { name: "" })).status).toBe(400);
    expect((await send("PATCH", `/api/projects/${MISSING}`, { status: "later" })).status).toBe(400);
    expect((await send("PATCH", `/api/projects/${MISSING}`, { name: "x" })).status).toBe(404);
    expect((await send("PATCH", "/api/projects/nope", { name: "" })).status).toBe(400);
  });

  it("adds an item, and re-adding the ticket updates it in place with 201", async () => {
    const project = await createProject("Events");
    const first = await send("POST", `/api/projects/${project.id}/items`, {
      kind: "jira",
      externalKey: " PROJ-1 ",
      title: "first",
    });
    expect(first.status).toBe(201);
    expect(first.body).toMatchObject({
      projectId: project.id,
      kind: "jira",
      externalKey: "PROJ-1",
      title: "first",
      priority: "medium",
      note: null,
      doneAt: null,
    });
    const again = await send("POST", `/api/projects/${project.id}/items`, {
      kind: "jira",
      externalKey: "PROJ-1",
      title: "renamed",
      priority: "urgent",
      note: "hot",
    });
    expect(again.status).toBe(201);
    expect(again.body).toMatchObject({
      id: first.body.id,
      title: "renamed",
      priority: "urgent",
      note: "hot",
    });
    // A second add without a note keeps the one it has.
    const third = await send("POST", `/api/projects/${project.id}/items`, {
      kind: "jira",
      externalKey: "PROJ-1",
      title: "renamed",
    });
    expect(third.body).toMatchObject({ priority: "urgent", note: "hot" });
    // Only the first add is an event.
    const added = await sql`SELECT payload FROM events WHERE type = 'project.item_added'`;
    expect(added.length).toBe(1);
    expect(added[0]!.payload).toEqual({
      projectId: project.id,
      itemId: first.body.id,
      kind: "jira",
      externalKey: "PROJ-1",
      priority: "medium",
    });
  });

  it("rejects bad item bodies", async () => {
    const project = await createProject("Events");
    for (const bad of [
      {},
      { kind: "note" },
      { kind: "email", title: "x" },
      { kind: "note", title: "" },
      { kind: "note", title: "x".repeat(501) },
      { kind: "note", title: "x", priority: "someday" },
      { kind: "note", title: "x", note: "n".repeat(1001) },
      { kind: "note", title: "x", externalKey: "k".repeat(201) },
    ]) {
      expect((await send("POST", `/api/projects/${project.id}/items`, bad)).status).toBe(400);
    }
  });

  it("includes only the open items and tasks in the overview, items most urgent first", async () => {
    const project = await createProject("Events");
    const add = (title: string, priority: string) =>
      send("POST", `/api/projects/${project.id}/items`, { kind: "note", title, priority });
    await add("low", "low");
    const urgent = await add("urgent", "urgent");
    const finished = await add("finished", "high");
    await send("PATCH", `/api/projects/items/${finished.body.id}`, { done: true });
    await sql`INSERT INTO tasks (title, scope, project_id) VALUES ('open t', 'daily', ${project.id})`;
    await sql`INSERT INTO tasks (title, scope, status, project_id) VALUES ('done t', 'daily', 'done', ${project.id})`;
    const overview = (await send("GET", `/api/projects/${project.id}`)).body as {
      project: { id: string };
      items: { title: string }[];
      openTasks: { title: string }[];
    };
    expect(overview.project.id).toBe(project.id);
    expect(overview.items.map((i) => i.title)).toEqual(["urgent", "low"]);
    expect(overview.openTasks.map((t) => t.title)).toEqual(["open t"]);
    expect(urgent.status).toBe(201);
  });

  it("patches an item and toggles done", async () => {
    const project = await createProject("Events");
    const item = await send("POST", `/api/projects/${project.id}/items`, {
      kind: "note",
      title: "t",
      note: "n",
    });
    const path = `/api/projects/items/${item.body.id}`;
    const patched = await send("PATCH", path, {
      title: "t2",
      priority: "high",
      note: null,
      done: true,
    });
    expect(patched.status).toBe(200);
    expect(patched.body).toMatchObject({ title: "t2", priority: "high", note: null });
    expect(typeof patched.body.doneAt).toBe("string");
    const reopened = await send("PATCH", path, { done: false });
    expect(reopened.body.doneAt).toBeNull();
    expect(reopened.body.title).toBe("t2");
  });

  it("rejects a bad item patch and 404s a missing or malformed item id", async () => {
    expect((await send("PATCH", `/api/projects/items/${MISSING}`, { title: "x" })).status).toBe(
      404,
    );
    expect((await send("PATCH", "/api/projects/items/nope", { title: "x" })).status).toBe(404);
    expect((await send("PATCH", `/api/projects/items/${MISSING}`, { title: "" })).status).toBe(400);
    expect((await send("PATCH", "/api/projects/items/nope", { done: "yes" })).status).toBe(400);
  });

  it("deletes an item, answering whether anything was removed", async () => {
    const project = await createProject("Events");
    const item = await send("POST", `/api/projects/${project.id}/items`, {
      kind: "note",
      title: "t",
    });
    const path = `/api/projects/items/${item.body.id}`;
    expect(await send("DELETE", path)).toEqual({ status: 200, body: { removed: true } });
    expect(await send("DELETE", path)).toEqual({ status: 200, body: { removed: false } });
    expect(await send("DELETE", "/api/projects/items/nope")).toEqual({
      status: 200,
      body: { removed: false },
    });
  });
});

describe("todo routes", () => {
  it("creates a todo, appends a note through a patch, and lists it", async () => {
    const created = await app.request("/api/todos", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "prep the demo", priority: "high" }),
    });
    expect(created.status).toBe(201);
    const todo = (await created.json()) as { id: string };

    await app.request(`/api/todos/${todo.id}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ status: "in_progress", note: "slides started" }),
    });

    const rows = (await (await app.request("/api/todos", { headers: auth })).json()) as {
      status: string;
      notes: { text: string }[];
    }[];
    expect(rows[0]!.status).toBe("in_progress");
    expect(rows[0]!.notes[0]!.text).toBe("slides started");
  });

  it("filters by status and rejects an unknown one", async () => {
    await app.request("/api/todos", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "open one" }),
    });
    const done = (await (
      await app.request("/api/todos?status=done", { headers: auth })
    ).json()) as unknown[];
    expect(done).toEqual([]);

    const bad = await app.request("/api/todos?status=maybe", { headers: auth });
    expect(bad.status).toBe(400);
  });

  it("requires authentication", async () => {
    expect((await app.request("/api/todos")).status).toBe(401);
  });
});

describe("job routes", () => {
  it("reports each registered job with whether it is due", async () => {
    const body = (await (await app.request("/api/jobs", { headers: auth })).json()) as {
      jobs: { name: string; due: boolean }[];
    };
    expect(body.jobs.map((j) => j.name)).toContain("consolidate-events");
    // Nothing has run yet, so everything is due.
    expect(body.jobs.every((j) => j.due)).toBe(true);
  });

  it("404s an unknown job rather than running something", async () => {
    const res = await app.request("/api/jobs/not-a-job/run", { method: "POST", headers: auth });
    expect(res.status).toBe(404);
  });
});
