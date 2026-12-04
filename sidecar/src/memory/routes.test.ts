import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import postgres from "postgres";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";
import { EMBED_DIM } from "../db/schema.ts";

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

// The embeddings provider config now lives in ~/.yarvis/settings.json, not
// Postgres — isolate every test from the developer's real one.
let settingsDir: string;
let originalSettingsPath: string | undefined;

beforeEach(async () => {
  await sql`TRUNCATE memories, tasks, chat_messages, chat_sessions RESTART IDENTITY CASCADE`;
  settingsDir = await mkdtemp(join(tmpdir(), "yarvis-memory-routes-"));
  originalSettingsPath = process.env.YARVIS_SETTINGS_PATH;
  process.env.YARVIS_SETTINGS_PATH = join(settingsDir, "settings.json");
});

afterEach(async () => {
  if (originalSettingsPath === undefined) delete process.env.YARVIS_SETTINGS_PATH;
  else process.env.YARVIS_SETTINGS_PATH = originalSettingsPath;
  await rm(settingsDir, { recursive: true, force: true });
});

afterAll(async () => {
  await sql.end();
});

describe("memory routes", () => {
  it("requires authentication", async () => {
    expect((await app.request("/api/memory")).status).toBe(401);
  });

  it("reports a memory past its validUntil as expired, with its window", async () => {
    await sql`INSERT INTO memories (content, valid_from, valid_until)
      VALUES ('GitHub is down', '2026-10-08T10:00:00Z', '2026-10-08T11:00:00Z')`;

    const page = (await (await app.request("/api/memory", { headers: auth })).json()) as {
      items: Record<string, unknown>[];
    };
    expect(page.items[0]).toMatchObject({
      content: "GitHub is down",
      validity: "expired",
      validFrom: "2026-10-08T10:00:00.000Z",
      validUntil: "2026-10-08T11:00:00.000Z",
    });
  });

  it("adds a note and lists it filtered by kind", async () => {
    const add = await app.request("/api/memory/notes", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ content: "remember to water the plants" }),
    });
    expect(add.status).toBe(201);

    const notes = (await (
      await app.request("/api/memory?kind=note", { headers: auth })
    ).json()) as { items: unknown[]; total: number };
    expect(notes.total).toBe(1);
  });

  it("ingests pasted text into retrievable doc chunks", async () => {
    const res = await app.request("/api/memory/ingest", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ text: "alpha beta gamma delta.", title: "notes" }),
    });
    expect(res.status).toBe(201);
    const result = (await res.json()) as { chunks: number; source: string };
    expect(result.chunks).toBeGreaterThanOrEqual(1);

    const docs = (await (await app.request("/api/memory?kind=doc", { headers: auth })).json()) as {
      items: unknown[];
      total: number;
    };
    expect(docs.total).toBe(result.chunks);
  });

  it("rejects ingest with neither url nor text", async () => {
    const res = await app.request("/api/memory/ingest", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "nothing" }),
    });
    expect(res.status).toBe(400);
  });

  it("builds an offline recap from completed tasks and notes", async () => {
    // Seed a completed task (completedAt = now, inside today's window).
    const create = await app.request("/api/tasks", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ title: "Ship the recap route", scope: "daily" }),
    });
    const task = (await create.json()) as { id: string };
    await app.request(`/api/tasks/${task.id}/complete`, {
      method: "POST",
      headers: auth,
    });
    await app.request("/api/memory/notes", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ content: "Reviewer asked for recap tests" }),
    });

    // No provider/model -> offline path returns the assembled material verbatim.
    const res = await app.request("/api/memory/recap", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ range: "day" }),
    });
    expect(res.status).toBe(200);
    const recap = (await res.json()) as {
      label: string;
      recap: string;
      tasks: unknown[];
      notes: unknown[];
    };
    expect(recap.label).toBe("today");
    expect(recap.tasks.length).toBe(1);
    expect(recap.notes.length).toBe(1);
    expect(recap.recap).toContain("Ship the recap route");
    expect(recap.recap).toContain("Reviewer asked for recap tests");
  });
});

describe("embeddings config routes", () => {
  it("requires authentication", async () => {
    expect((await app.request("/api/memory/embeddings/config")).status).toBe(401);
  });

  it("saves and reads back the config", async () => {
    const put = await app.request("/api/memory/embeddings/config", {
      method: "PUT",
      headers: jsonAuth,
      body: JSON.stringify({
        baseUrl: "http://localhost:11434/v1",
        model: "nomic-embed-text",
        apiKind: "openai",
        dimensions: EMBED_DIM,
        headerNames: [],
      }),
    });
    expect(put.status).toBe(200);

    const get = await app.request("/api/memory/embeddings/config", { headers: auth });
    const { config: saved } = (await get.json()) as { config: { model: string } | null };
    expect(saved?.model).toBe("nomic-embed-text");
  });

  it("rejects a dimension that doesn't match the memories column", async () => {
    const res = await app.request("/api/memory/embeddings/config", {
      method: "PUT",
      headers: jsonAuth,
      body: JSON.stringify({
        baseUrl: "http://localhost:11434/v1",
        model: "wrong-dims",
        apiKind: "openai",
        dimensions: EMBED_DIM + 1,
        headerNames: [],
      }),
    });
    expect(res.status).toBe(400);
  });

  it("rejects malformed input", async () => {
    const res = await app.request("/api/memory/embeddings/config", {
      method: "PUT",
      headers: jsonAuth,
      body: JSON.stringify({ baseUrl: "not a url" }),
    });
    expect(res.status).toBe(400);
  });

  it("deletes the configured provider", async () => {
    await app.request("/api/memory/embeddings/config", {
      method: "PUT",
      headers: jsonAuth,
      body: JSON.stringify({
        baseUrl: "http://localhost:11434/v1",
        model: "nomic-embed-text",
        apiKind: "openai",
        dimensions: EMBED_DIM,
        headerNames: [],
      }),
    });
    const del = await app.request("/api/memory/embeddings/config", {
      method: "DELETE",
      headers: auth,
    });
    expect(await del.json()).toEqual({ deleted: true });

    const get = await app.request("/api/memory/embeddings/config", { headers: auth });
    expect(((await get.json()) as { config: unknown }).config).toBeNull();
  });
});

describe("POST /api/memory/reembed", () => {
  it("requires authentication", async () => {
    expect((await app.request("/api/memory/reembed", { method: "POST" })).status).toBe(401);
  });

  it("re-embeds stored memories and reports the count", async () => {
    await app.request("/api/memory/notes", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ content: "remember to water the plants" }),
    });
    const res = await app.request("/api/memory/reembed", { method: "POST", headers: auth });
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ reembedded: 1 });
  });
});

describe("memory routes: browse, search, add and delete", () => {
  async function addMemory(body: Record<string, unknown>) {
    return app.request("/api/memory", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify(body),
    });
  }

  it("adds a memory as a fact by default and finds it by search", async () => {
    const add = await addMemory({ content: "my favorite database is PostgreSQL" });
    expect(add.status).toBe(201);
    const created = (await add.json()) as Record<string, unknown>;
    expect(created).toMatchObject({
      content: "my favorite database is PostgreSQL",
      kind: "fact",
      sourceRef: null,
      supersededAt: null,
      validUntil: null,
      confirmCount: 0,
      validity: "current",
    });
    await addMemory({ content: "I love hiking in the mountains", kind: "preference" });

    const res = await app.request("/api/memory/search?q=favorite%20database&limit=1", {
      headers: auth,
    });
    expect(res.status).toBe(200);
    const hits = (await res.json()) as Record<string, unknown>[];
    expect(hits.length).toBe(1);
    expect(hits[0]).toMatchObject({ id: created.id, validity: "current" });
    expect(typeof hits[0]!.score).toBe("number");
    expect(typeof hits[0]!.similarity).toBe("number");
    expect(typeof hits[0]!.strength).toBe("number");
  });

  it("requires a query to search", async () => {
    expect((await app.request("/api/memory/search", { headers: auth })).status).toBe(400);
  });

  it("refuses the kinds only the jobs write, and empty content", async () => {
    expect((await addMemory({ content: "x", kind: "day-summary" })).status).toBe(400);
    expect((await addMemory({ content: "x", kind: "doc" })).status).toBe(400);
    expect((await addMemory({ content: "" })).status).toBe(400);
    expect((await addMemory({ kind: "fact" })).status).toBe(400);
  });

  it("files a note as a note whatever kind the body names", async () => {
    const res = await app.request("/api/memory/notes", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ content: "buy milk", kind: "preference" }),
    });
    expect(res.status).toBe(201);
    expect(((await res.json()) as { kind: string }).kind).toBe("note");
  });

  it("rejects an unknown kind filter rather than ignoring it", async () => {
    const res = await app.request("/api/memory?kind=note&kind=nope", { headers: auth });
    expect(res.status).toBe(400);
    expect(await res.json()).toEqual({ error: "unknown kind: nope" });
  });

  it("filters by several kinds and pages with a total", async () => {
    await addMemory({ content: "a fact" });
    await addMemory({ content: "a preference", kind: "preference" });
    await addMemory({ content: "a project", kind: "project" });

    const res = await app.request("/api/memory?kind=fact&kind=project&limit=1&offset=1", {
      headers: auth,
    });
    const page = (await res.json()) as { items: { content: string }[]; total: number };
    expect(page).toMatchObject({ total: 2, limit: 1, offset: 1 });
    // Newest first, so the second of the two is the older fact.
    expect(page.items.map((m) => m.content)).toEqual(["a fact"]);
  });

  it("falls back to the default page for a bad limit or offset, and caps the limit", async () => {
    const bad = (await (
      await app.request("/api/memory?limit=abc&offset=-3", { headers: auth })
    ).json()) as { limit: number; offset: number };
    expect(bad).toMatchObject({ limit: 100, offset: 0 });

    const big = (await (await app.request("/api/memory?limit=9999", { headers: auth })).json()) as {
      limit: number;
    };
    expect(big.limit).toBe(500);
  });

  it("shows corrected memories only when asked", async () => {
    await sql`INSERT INTO memories (content, superseded_at) VALUES ('old claim', now())`;
    await addMemory({ content: "new claim" });

    const live = (await (await app.request("/api/memory", { headers: auth })).json()) as {
      total: number;
    };
    expect(live.total).toBe(1);
    const all = (await (
      await app.request("/api/memory?includeSuperseded=true", { headers: auth })
    ).json()) as { total: number };
    expect(all.total).toBe(2);
  });

  it("deletes a memory and reports whether it existed", async () => {
    const created = (await (await addMemory({ content: "short-lived" })).json()) as { id: string };
    const del = await app.request(`/api/memory/${created.id}`, { method: "DELETE", headers: auth });
    expect(await del.json()).toEqual({ deleted: true });
    const again = await app.request(`/api/memory/${created.id}`, {
      method: "DELETE",
      headers: auth,
    });
    expect(await again.json()).toEqual({ deleted: false });
  });
});

describe("memory routes: ingest and recap edges", () => {
  it("stores each chunk's source and position, titled by the given title", async () => {
    const res = await app.request("/api/memory/ingest", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ text: "alpha beta gamma.", title: "my notes" }),
    });
    expect(await res.json()).toEqual({ source: "my notes", chunks: 1 });
    const [row] = await sql<{ kind: string; metadata: Record<string, unknown> }[]>`
      SELECT kind, metadata FROM memories`;
    expect(row!.kind).toBe("doc");
    expect(row!.metadata).toMatchObject({ source: "my notes", title: "my notes", chunk: 0, of: 1 });
  });

  it("names untitled pasted text as such", async () => {
    const res = await app.request("/api/memory/ingest", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ text: "alpha beta gamma." }),
    });
    expect(await res.json()).toEqual({ source: "pasted text", chunks: 1 });
  });

  it("refuses to fetch a loopback URL, as a 502", async () => {
    const res = await app.request("/api/memory/ingest", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ url: "http://127.0.0.1:9/secret" }),
    });
    expect(res.status).toBe(502);
    expect(typeof ((await res.json()) as { error: unknown }).error).toBe("string");
    expect(Number((await sql`SELECT count(*)::int AS n FROM memories`)[0]!.n)).toBe(0);
  });

  it("rejects a recap range it doesn't know", async () => {
    const res = await app.request("/api/memory/recap", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ range: "month" }),
    });
    expect(res.status).toBe(400);
  });

  it("falls back to the raw material when the model can't be reached", async () => {
    await app.request("/api/memory/notes", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ content: "Reviewer asked for recap tests" }),
    });
    const res = await app.request("/api/memory/recap", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ range: "week", provider: "no-such-provider", model: "m" }),
    });
    expect(res.status).toBe(200);
    const recap = (await res.json()) as { label: string; recap: string };
    expect(recap.label).toBe("this week");
    expect(recap.recap.startsWith("(could not summarize: ")).toBe(true);
    expect(recap.recap).toContain("Reviewer asked for recap tests");
  });
});

describe("embeddings health", () => {
  it("reports the active embedder and what the stored memories were made by", async () => {
    await app.request("/api/memory/notes", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ content: "one" }),
    });
    await sql`INSERT INTO memories (content, embedding)
      SELECT 'legacy', embedding FROM memories LIMIT 1`;

    const res = await app.request("/api/memory/embeddings/config", { headers: auth });
    const body = (await res.json()) as {
      config: unknown;
      health: {
        active: unknown;
        stored: { embedder: unknown; count: number }[];
        mismatchedCount: number;
        ok: boolean;
      };
    };
    expect(body.config).toBeNull();
    expect(body.health.active).toEqual({ kind: "hash", model: "hash", dim: EMBED_DIM });
    expect(body.health.mismatchedCount).toBe(1);
    expect(body.health.ok).toBe(false);
    // jsonb orders an object's keys its own way, so the groups are compared as values.
    expect(body.health.stored).toHaveLength(2);
    expect(body.health.stored).toContainEqual({ embedder: null, count: 1 });
    expect(body.health.stored).toContainEqual({
      embedder: { kind: "hash", model: "hash", dim: EMBED_DIM },
      count: 1,
    });
  });

  it("fills in the config's defaults when the body leaves them out", async () => {
    const res = await app.request("/api/memory/embeddings/config", {
      method: "PUT",
      headers: jsonAuth,
      body: JSON.stringify({
        baseUrl: "http://localhost:11434/v1",
        model: "nomic-embed-text",
        dimensions: EMBED_DIM,
      }),
    });
    expect(await res.json()).toEqual({
      baseUrl: "http://localhost:11434/v1",
      model: "nomic-embed-text",
      apiKind: "openai",
      dimensions: EMBED_DIM,
      headerNames: [],
    });
  });
});
