import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import postgres from "postgres";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";

// The route contract server/crates/yarvis-server/tests/app/todos.rs checks
// against the Rust port; the two should agree.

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
const jsonAuth = {
  Authorization: "Bearer test-token",
  "Content-Type": "application/json",
};

type Todo = {
  id: string;
  title: string;
  status: string;
  priority: string;
  dueAt: string | null;
  closedAt: string | null;
  notes: { at: string; text: string }[];
};

async function create(body: Record<string, unknown>): Promise<Response> {
  return app.request("/api/todos", {
    method: "POST",
    headers: jsonAuth,
    body: JSON.stringify(body),
  });
}

async function patch(id: string, body: Record<string, unknown>): Promise<Response> {
  return app.request(`/api/todos/${id}`, {
    method: "PATCH",
    headers: jsonAuth,
    body: JSON.stringify(body),
  });
}

beforeEach(async () => {
  await sql`TRUNCATE agent_todos, events RESTART IDENTITY CASCADE`;
});

afterAll(async () => {
  await sql.end();
});

describe("todo routes", () => {
  it("creates, reads, lists and deletes a todo", async () => {
    const res = await create({ title: "  draft the demo script  ", priority: "high" });
    expect(res.status).toBe(201);
    const todo = (await res.json()) as Todo;
    expect(todo.title).toBe("draft the demo script");
    expect(todo.status).toBe("pending");

    const got = await app.request(`/api/todos/${todo.id}`, { headers: jsonAuth });
    expect(((await got.json()) as Todo).id).toBe(todo.id);

    const list = (await (await app.request("/api/todos", { headers: jsonAuth })).json()) as Todo[];
    expect(list.map((t) => t.id)).toEqual([todo.id]);

    const del = await app.request(`/api/todos/${todo.id}`, {
      method: "DELETE",
      headers: jsonAuth,
    });
    expect(await del.json()).toEqual({ deleted: true });
  });

  it("refuses a bad body", async () => {
    expect((await create({ title: "" })).status).toBe(400);
    expect((await create({ title: "x".repeat(501) })).status).toBe(400);
    expect((await create({ title: "t", details: "x".repeat(4001) })).status).toBe(400);
    expect((await create({ title: "t", priority: "someday" })).status).toBe(400);
    expect((await create({ title: "t", dueAt: "nope" })).status).toBe(400);
  });

  it("refuses an unknown status or a malformed projectId in the list", async () => {
    const status = await app.request("/api/todos?status=later", { headers: jsonAuth });
    expect(status.status).toBe(400);
    const project = await app.request("/api/todos?projectId=nope", { headers: jsonAuth });
    expect(project.status).toBe(400);
  });

  it("answers 404 for a malformed or missing id", async () => {
    const missing = "00000000-0000-0000-0000-000000000000";
    for (const id of ["nope", missing]) {
      expect((await app.request(`/api/todos/${id}`, { headers: jsonAuth })).status).toBe(404);
      expect((await patch(id, { title: "x" })).status).toBe(404);
    }
  });

  it("closes, reopens and logs notes through PATCH", async () => {
    const todo = (await (await create({ title: "t" })).json()) as Todo;

    const closed = (await (
      await patch(todo.id, { status: "done", note: "shipped" })
    ).json()) as Todo;
    expect(closed.closedAt).not.toBeNull();
    expect(closed.notes.map((n) => n.text)).toEqual(["shipped"]);

    const reopened = (await (await patch(todo.id, { status: "pending" })).json()) as Todo;
    expect(reopened.closedAt).toBeNull();
    expect(reopened.notes).toHaveLength(1);
  });

  it("sets and clears a due date, and refuses an empty one", async () => {
    const todo = (await (await create({ title: "t" })).json()) as Todo;

    const dated = (await (
      await patch(todo.id, { dueAt: "2026-09-01T09:00:00+02:00" })
    ).json()) as Todo;
    expect(dated.dueAt).toBe("2026-09-01T07:00:00.000Z");

    expect((await patch(todo.id, { dueAt: "" })).status).toBe(400);

    const cleared = (await (await patch(todo.id, { dueAt: null })).json()) as Todo;
    expect(cleared.dueAt).toBeNull();
  });

  it("counts length limits in code points", async () => {
    const todo = (await (await create({ title: "t" })).json()) as Todo;
    // Each emoji is one code point but two UTF-16 units.
    expect((await patch(todo.id, { note: "😀".repeat(2000) })).status).toBe(200);
    expect((await patch(todo.id, { note: "😀".repeat(2001) })).status).toBe(400);
  });
});
