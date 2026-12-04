import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { MockLanguageModelV3 } from "ai/test";
import { Hono } from "hono";
import postgres from "postgres";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";
import { createCustomProvider, deleteCustomProvider } from "../customProviders/service.ts";
import { catalog } from "./catalog.ts";
import { createOmniRoutes } from "./routes.ts";

const config: Config = {
  port: 0,
  token: "test-token",
  tokenGenerated: false,
  attentionToken: "test-attention-token",
  mcpToken: "test-mcp-token",
  allowedOrigins: null,
  databaseUrl: undefined,
  workspacesRoot: "/tmp/yarvis-test-workspaces",
  secrets: {}, // no provider keys configured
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

const sampleSpec = {
  root: "root",
  elements: { root: { type: "Tasks", props: {}, children: [] } },
};

describe("omni routes", () => {
  it("rejects a generate request with an invalid body", async () => {
    const res = await app.request("/api/omni/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ messages: [] }), // missing provider/model
    });
    expect(res.status).toBe(400);
  });

  it("rejects a generate request that sends its own system prompt", async () => {
    const res = await app.request("/api/omni/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        system: "You generate UI.",
        messages: [{ role: "user", content: "show my tasks" }],
        provider: "anthropic",
        model: "claude-sonnet-4-6",
      }),
    });
    expect(res.status).toBe(400);
    // The schema's error, not the missing provider key's: the body is refused
    // before any model is resolved.
    const { error } = (await res.json()) as { error: { formErrors: string[] } };
    expect(error.formErrors.join(" ")).toContain("system");
  });

  it("returns 400 when the chosen provider has no configured key", async () => {
    const res = await app.request("/api/omni/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        messages: [{ role: "user", content: "show my tasks" }],
        provider: "anthropic",
        model: "claude-sonnet-4-6",
      }),
    });
    expect(res.status).toBe(400);
    expect(((await res.json()) as { error: string }).error).toContain("Anthropic API key");
  });

  it("rejects a conversation that ends on an assistant turn", async () => {
    const res = await app.request("/api/omni/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        messages: [
          { role: "user", content: "show my tasks" },
          { role: "assistant", content: "Sure, here is" },
        ],
        provider: "anthropic",
        model: "claude-sonnet-4-6",
      }),
    });
    expect(res.status).toBe(400);
  });

  it("sends the model the catalog's prompt and streams its reply", async () => {
    const model = new MockLanguageModelV3({
      doStream: async () => ({
        stream: new ReadableStream({
          start(controller) {
            for (const part of [
              { type: "text-start", id: "t1" },
              { type: "text-delta", id: "t1", delta: "Here you go." },
              { type: "text-end", id: "t1" },
              {
                type: "finish",
                finishReason: { unified: "stop", raw: undefined },
                usage: {
                  inputTokens: { total: 1, noCache: 1, cacheRead: 0, cacheWrite: 0 },
                  outputTokens: { total: 1, text: 1, reasoning: 0 },
                },
              },
            ]) {
              controller.enqueue(part as never);
            }
            controller.close();
          },
        }),
      }),
    });
    const omni = new Hono().route(
      "/",
      createOmniRoutes(config, { resolveModel: async () => model }),
    );
    const res = await omni.request("/generate", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        messages: [{ role: "user", content: "show my tasks" }],
        provider: "anthropic",
        model: "claude-sonnet-4-6",
      }),
    });
    expect(res.status).toBe(200);
    const body = await res.text();
    expect(body).toContain('"type":"delta","text":"Here you go."');
    expect(body).toContain('"type":"done"');
    expect(body).toBe('data: {"type":"delta","text":"Here you go."}\n\ndata: {"type":"done"}\n\n');
    expect(model.doStreamCalls[0]?.maxOutputTokens).toBe(8000);
    const prompt = model.doStreamCalls[0]?.prompt ?? [];
    expect(prompt[0]).toEqual({
      role: "system",
      content: catalog.prompt({ mode: "inline", editModes: ["patch"] }),
    });
  });

  const turn = { role: "user", content: "show my tasks" };
  const generate = (body: Record<string, unknown>) =>
    app.request("/api/omni/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        messages: [turn],
        provider: "anthropic",
        model: "claude-sonnet-4-6",
        ...body,
      }),
    });
  /** Whether the body got past the schema, to fail on the missing provider key. */
  const accepted = async (body: Record<string, unknown>) => {
    const res = await generate(body);
    expect(res.status).toBe(400);
    const { error } = (await res.json()) as { error: unknown };
    return typeof error === "string" && error.includes("API key");
  };

  it("holds a generate request to its message and field limits", async () => {
    // The length cap counts code points, so an astral character counts once.
    expect(await accepted({ messages: [{ ...turn, content: "😀".repeat(32 * 1024) }] })).toBe(true);
    expect(await accepted({ messages: [{ ...turn, content: "a".repeat(32 * 1024 + 1) }] })).toBe(
      false,
    );
    expect(await accepted({ messages: Array(200).fill(turn) })).toBe(true);
    expect(await accepted({ messages: Array(201).fill(turn) })).toBe(false);
    expect(await accepted({ messages: [{ ...turn, role: "system" }] })).toBe(false);
    expect(await accepted({ messages: [{ role: "user" }] })).toBe(false);
    expect(await accepted({ provider: "" })).toBe(false);
    expect(await accepted({ model: "" })).toBe(false);
    expect(await accepted({ effort: null })).toBe(false);
    // Only the top level is strict.
    expect(await accepted({ messages: [{ ...turn, id: "m1" }] })).toBe(true);
  });

  it("accepts the longest conversation the limits allow", async () => {
    const message = { ...turn, content: "a".repeat(32 * 1024) };
    expect(await accepted({ messages: Array(200).fill(message) })).toBe(true);
  });

  it("returns 400 for a provider that doesn't exist", async () => {
    for (const [provider, expected] of [
      ["nope", "unknown provider: nope"],
      ["custom:missing", "unknown custom provider: missing"],
    ]) {
      const res = await generate({ provider });
      expect(res.status).toBe(400);
      expect(((await res.json()) as { error: string }).error).toBe(expected!);
    }
  });

  it("ends the stream with an error event when the provider fails", async () => {
    const model = new MockLanguageModelV3({
      doStream: async () => {
        throw Object.assign(new Error("model not found"), { statusCode: 404 });
      },
    });
    const omni = new Hono().route(
      "/",
      createOmniRoutes(config, { resolveModel: async () => model }),
    );
    const res = await omni.request("/generate", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ messages: [turn], provider: "anthropic", model: "m" }),
    });
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toContain("text/event-stream");
    expect(await res.text()).toBe(
      'data: {"type":"error","message":"model not found (status 404)"}\n\n',
    );
  });

  it("rejects an effort level the SDK doesn't name", async () => {
    const res = await app.request("/api/omni/generate", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        messages: [{ role: "user", content: "x" }],
        provider: "anthropic",
        model: "claude-sonnet-4-6",
        effort: "ludicrous",
      }),
    });
    expect(res.status).toBe(400);
  });

  it("streams through a LiteLLM-shaped proxy and sends the chosen effort", async () => {
    // A streamed Responses reply whose reasoning item has no `summary`, as LiteLLM sends one.
    const reasoning = { type: "reasoning", id: "rs_1", content: [], encrypted_content: "sig" };
    const done = {
      type: "message",
      id: "msg_1",
      status: "completed",
      role: "assistant",
      content: [{ type: "output_text", text: "Here.", annotations: [] }],
    };
    const response = { id: "resp_1", created_at: 0, model: "m", object: "response", output: [] };
    const events = [
      { type: "response.created", response: { ...response, status: "in_progress" } },
      { type: "response.output_item.added", output_index: 0, item: reasoning },
      { type: "response.output_item.done", output_index: 0, item: reasoning },
      {
        type: "response.output_item.added",
        output_index: 1,
        item: { ...done, status: "in_progress", content: [] },
      },
      {
        type: "response.output_text.delta",
        item_id: "msg_1",
        output_index: 1,
        content_index: 0,
        delta: "Here.",
      },
      { type: "response.output_item.done", output_index: 1, item: done },
      {
        type: "response.completed",
        response: {
          ...response,
          status: "completed",
          output: [reasoning, done],
          usage: { input_tokens: 1, output_tokens: 1, total_tokens: 2 },
        },
      },
    ];
    const bodies: Record<string, unknown>[] = [];
    const gateway = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      async fetch(req) {
        bodies.push((await req.json()) as Record<string, unknown>);
        return new Response(
          events.map((e) => `event: ${e.type}\ndata: ${JSON.stringify(e)}\n\n`).join(""),
          { headers: { "content-type": "text/event-stream" } },
        );
      },
    });
    const row = await createCustomProvider({
      name: "litellm",
      baseUrl: `http://127.0.0.1:${gateway.port}/v1`,
      apiKind: "openai",
      models: [{ id: "bedrock-claude-opus-5-5", capabilities: ["chat", "reasoning"] }],
      headerNames: [],
    });
    config.customProviderSecrets[row.id] = { apiKey: "sk-fake", headers: {} };
    try {
      const res = await app.request("/api/omni/generate", {
        method: "POST",
        headers: jsonAuth,
        body: JSON.stringify({
          messages: [{ role: "user", content: "show my tasks" }],
          provider: `custom:${row.id}`,
          model: "bedrock-claude-opus-5-5",
          effort: "medium",
        }),
      });
      const stream = await res.text();
      expect(stream).toContain("Here.");
      expect(stream).not.toContain('"type":"error"');
      expect((bodies[0]?.reasoning as { effort?: string } | undefined)?.effort).toBe("medium");
      expect(bodies[0]?.store).toBe(false);
    } finally {
      gateway.stop(true);
      delete config.customProviderSecrets[row.id];
      await deleteCustomProvider(row.id);
    }
  });

  it("requires the bearer token", async () => {
    const res = await app.request("/api/omni/generate", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        messages: [{ role: "user", content: "x" }],
        provider: "anthropic",
        model: "claude-sonnet-4-6",
      }),
    });
    expect(res.status).toBe(401);
  });

  it("returns 503 for layout routes when no database is configured", async () => {
    const list = await app.request("/api/omni/layouts", { headers: jsonAuth });
    expect(list.status).toBe(503);

    const save = await app.request("/api/omni/layouts", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "x", spec: { root: "r", elements: {} } }),
    });
    expect(save.status).toBe(503);
  });
});

const url = process.env.TEST_DATABASE_URL ?? "postgres://localhost:5432/yarvis_test";
const sql = postgres(url, { max: 1 });
const dbApp = createApp({ ...config, databaseUrl: url });

beforeEach(async () => {
  await sql`TRUNCATE omni_layouts RESTART IDENTITY CASCADE`;
});

afterAll(async () => {
  await sql.end();
});

describe("omni layout routes (with database)", () => {
  it("saves a layout and lists it as a summary without the spec", async () => {
    const save = await dbApp.request("/api/omni/layouts", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "Dashboard", spec: sampleSpec }),
    });
    expect(save.status).toBe(201);

    const list = await dbApp.request("/api/omni/layouts", { headers: jsonAuth });
    expect(list.status).toBe(200);
    const rows = (await list.json()) as Array<Record<string, unknown>>;
    expect(rows).toHaveLength(1);
    expect(rows[0]!.name).toBe("Dashboard");
    expect(rows[0]).not.toHaveProperty("spec");
  });

  it("round-trips the full spec on get by id", async () => {
    const save = await dbApp.request("/api/omni/layouts", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "Daily", spec: sampleSpec }),
    });
    const { id } = (await save.json()) as { id: string };

    const get = await dbApp.request(`/api/omni/layouts/${id}`, {
      headers: jsonAuth,
    });
    expect(get.status).toBe(200);
    expect(((await get.json()) as { spec: unknown }).spec).toEqual(sampleSpec);
  });

  const save = (body: unknown) =>
    dbApp.request("/api/omni/layouts", {
      method: "POST",
      headers: jsonAuth,
      body: typeof body === "string" ? body : JSON.stringify(body),
    });

  it("answers a save with the whole row, and re-saving a name keeps its id", async () => {
    const first = await save({ name: "Daily", spec: sampleSpec });
    expect(first.status).toBe(201);
    const row = (await first.json()) as Record<string, unknown>;
    expect(Object.keys(row).sort()).toEqual(["createdAt", "id", "name", "spec", "updatedAt"]);
    expect(row.spec).toEqual(sampleSpec);

    const again = await save({ name: "Daily", spec: { root: "r", elements: {} } });
    expect(again.status).toBe(201);
    const updated = (await again.json()) as Record<string, unknown>;
    expect(updated.id).toBe(row.id);
    expect(updated.createdAt).toBe(row.createdAt);
    expect(updated.spec).toEqual({ root: "r", elements: {} });
  });

  it("keeps spec keys it doesn't name and ignores other body keys", async () => {
    const spec = { ...sampleSpec, state: { tab: 1 } };
    const res = await save({ name: "x", spec, extra: true });
    expect(res.status).toBe(201);
    expect(((await res.json()) as { spec: unknown }).spec).toEqual(spec);
  });

  it("holds a saved layout to its name and spec rules", async () => {
    expect((await save({ name: "😀".repeat(120), spec: sampleSpec })).status).toBe(201);
    for (const body of [
      { name: "", spec: sampleSpec },
      { name: "a".repeat(121), spec: sampleSpec },
      { spec: sampleSpec },
      { name: "x" },
      { name: "x", spec: { root: "", elements: {} } },
      { name: "x", spec: { root: "r" } },
      { name: "x", spec: { root: "r", elements: [] } },
      { name: "x", spec: [] },
      "not json",
    ]) {
      expect((await save(body)).status).toBe(400);
    }
  });

  it("answers a delete with ok", async () => {
    const { id } = (await (await save({ name: "Temp", spec: sampleSpec })).json()) as {
      id: string;
    };
    const del = await dbApp.request(`/api/omni/layouts/${id}`, {
      method: "DELETE",
      headers: jsonAuth,
    });
    expect(await del.json()).toEqual({ ok: true });
  });

  it("refuses an id that isn't an RFC UUID", async () => {
    const status = async (id: string) =>
      (await dbApp.request(`/api/omni/layouts/${id}`, { headers: jsonAuth })).status;
    // Right shape, but no such version or variant.
    expect(await status("11111111-1111-1111-1111-111111111111")).toBe(400);
    expect(await status("11111111-1111-9111-8111-111111111111")).toBe(400);
    expect(await status("ffffffff-ffff-ffff-ffff-ffffffffffff")).toBe(404);
    expect(await status("ABCDEF00-0000-4000-A000-000000000000")).toBe(404);
  });

  it("rejects a layout with a malformed spec", async () => {
    const res = await dbApp.request("/api/omni/layouts", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "Bad", spec: { elements: {} } }), // no root
    });
    expect(res.status).toBe(400);
  });

  it("returns 400 for a non-uuid id and 404 for an unknown one", async () => {
    expect(
      (await dbApp.request("/api/omni/layouts/not-a-uuid", { headers: jsonAuth })).status,
    ).toBe(400);

    const missing = "00000000-0000-0000-0000-000000000000";
    expect(
      (await dbApp.request(`/api/omni/layouts/${missing}`, { headers: jsonAuth })).status,
    ).toBe(404);
    expect(
      (
        await dbApp.request(`/api/omni/layouts/${missing}`, {
          method: "DELETE",
          headers: jsonAuth,
        })
      ).status,
    ).toBe(404);
  });

  it("deletes a saved layout", async () => {
    const save = await dbApp.request("/api/omni/layouts", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "Temp", spec: sampleSpec }),
    });
    const { id } = (await save.json()) as { id: string };

    const del = await dbApp.request(`/api/omni/layouts/${id}`, {
      method: "DELETE",
      headers: jsonAuth,
    });
    expect(del.status).toBe(200);
    expect((await dbApp.request(`/api/omni/layouts/${id}`, { headers: jsonAuth })).status).toBe(
      404,
    );
  });
});
