import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";
import { withSection } from "../settings/store.ts";

let dir: string;
let originalPath: string | undefined;
let server: ReturnType<typeof Bun.serve> | undefined;

const config: Config = {
  port: 0,
  token: "test-token",
  tokenGenerated: false,
  attentionToken: "test-attention-token",
  mcpToken: "test-mcp-token",
  allowedOrigins: null,
  databaseUrl: undefined,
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

beforeEach(async () => {
  dir = await mkdtemp(join(tmpdir(), "yarvis-custom-providers-routes-"));
  originalPath = process.env.YARVIS_SETTINGS_PATH;
  process.env.YARVIS_SETTINGS_PATH = join(dir, "settings.json");
});

afterEach(async () => {
  server?.stop(true);
  server = undefined;
  config.customProviderSecrets = {};
  if (originalPath === undefined) delete process.env.YARVIS_SETTINGS_PATH;
  else process.env.YARVIS_SETTINGS_PATH = originalPath;
  await rm(dir, { recursive: true, force: true });
});

describe("custom provider routes", () => {
  it("creates, lists, and updates a provider", async () => {
    const createRes = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "litellm",
        baseUrl: "https://litellm.example.com/v1",
        apiKind: "openai",
        models: ["gpt-4o"],
        headerNames: ["X-Tenant"],
      }),
    });
    expect(createRes.status).toBe(201);
    const created = (await createRes.json()) as { id: string; name: string };
    expect(created.name).toBe("litellm");

    const listRes = await app.request("/api/custom-providers", {
      headers: jsonAuth,
    });
    expect(listRes.status).toBe(200);
    const rows = (await listRes.json()) as { id: string }[];
    expect(rows.map((r) => r.id)).toContain(created.id);

    const patchRes = await app.request(`/api/custom-providers/${created.id}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ models: ["gpt-4o-mini"] }),
    });
    expect(patchRes.status).toBe(200);
    const updated = (await patchRes.json()) as { models: unknown[] };
    // A bare id is still accepted and reads back as a chat model.
    expect(updated.models).toEqual([{ id: "gpt-4o-mini", capabilities: ["chat"] }]);
  });

  it("rejects invalid input", async () => {
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ name: "x", baseUrl: "not-a-url", apiKind: "openai" }),
    });
    expect(res.status).toBe(400);
  });

  it("accepts a loopback baseUrl for a local provider (e.g. Ollama)", async () => {
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "ollama",
        baseUrl: "http://localhost:11434/v1",
        apiKind: "openai-chat",
      }),
    });
    expect(res.status).toBe(201);
  });

  it("accepts an ollama-kind provider at the server root", async () => {
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "ollama native",
        baseUrl: "http://localhost:11434",
        apiKind: "ollama",
      }),
    });
    expect(res.status).toBe(201);
  });

  it("accepts a systemone-kind provider", async () => {
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "system one",
        baseUrl: "http://localhost:11434",
        apiKind: "systemone",
      }),
    });
    expect(res.status).toBe(201);
  });

  it("still rejects non-loopback private baseUrls", async () => {
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "lan",
        baseUrl: "http://192.168.1.10:11434/v1",
        apiKind: "openai-chat",
      }),
    });
    expect(res.status).toBe(400);
  });

  it("deletes a provider", async () => {
    const createRes = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "doomed",
        baseUrl: "https://example.com",
        apiKind: "anthropic",
        models: [],
        headerNames: [],
      }),
    });
    const { id } = (await createRes.json()) as { id: string };

    const del = await app.request(`/api/custom-providers/${id}`, {
      method: "DELETE",
      headers: jsonAuth,
    });
    expect(del.status).toBe(204);

    const missing = await app.request(`/api/custom-providers/${id}`, {
      headers: jsonAuth,
    });
    expect(missing.status).toBe(404);
  });

  it("requires authentication", async () => {
    const res = await app.request("/api/custom-providers");
    expect(res.status).toBe(401);
  });

  it("saves capability tags per model", async () => {
    const models = [
      { id: "bedrock-claude-opus-5-5", capabilities: ["chat", "vision", "reasoning"] },
      { id: "whisper-1", capabilities: ["stt"] },
    ];
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "litellm",
        baseUrl: "https://litellm.example.com/v1",
        apiKind: "openai",
        models,
      }),
    });
    expect(res.status).toBe(201);
    expect(((await res.json()) as { models: unknown }).models).toEqual(models);
  });

  async function create(body: Record<string, unknown>): Promise<Response> {
    return app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify(body),
    });
  }

  const valid = {
    name: "litellm",
    baseUrl: "https://litellm.example.com/v1",
    apiKind: "openai",
  };

  it("gets one provider by id", async () => {
    const created = (await (await create(valid)).json()) as { id: string };
    const res = await app.request(`/api/custom-providers/${created.id}`, { headers: jsonAuth });
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ ...created });
    expect(created).toMatchObject({ models: [], headerNames: [] });
  });

  it("answers 404 updating or deleting an unknown provider", async () => {
    const patch = await app.request("/api/custom-providers/missing", {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ name: "x" }),
    });
    expect(patch.status).toBe(404);
    expect(await patch.json()).toEqual({ error: "not found" });
    const del = await app.request("/api/custom-providers/missing", {
      method: "DELETE",
      headers: jsonAuth,
    });
    expect(del.status).toBe(404);
  });

  it("validates a patch before looking the provider up", async () => {
    const res = await app.request("/api/custom-providers/missing", {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ baseUrl: "http://10.0.0.1/v1" }),
    });
    expect(res.status).toBe(400);
  });

  it("rejects a patch that nulls a field or empties the name", async () => {
    const { id } = (await (await create(valid)).json()) as { id: string };
    for (const body of [{ name: null }, { name: "" }, { models: null }, { apiKind: "grpc" }]) {
      const res = await app.request(`/api/custom-providers/${id}`, {
        method: "PATCH",
        headers: jsonAuth,
        body: JSON.stringify(body),
      });
      expect(res.status).toBe(400);
    }
  });

  it("rejects a body that isn't JSON, or a null list on create", async () => {
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: "{not json",
    });
    expect(res.status).toBe(400);
    expect((await create({ ...valid, models: null })).status).toBe(400);
    expect((await create({ ...valid, headerNames: null })).status).toBe(400);
    expect((await create({ ...valid, name: "" })).status).toBe(400);
    expect((await create({ ...valid, name: "line\nbreak" })).status).toBe(400);
    expect((await create({ ...valid, name: "tab\there" })).status).toBe(400);
  });

  it("refuses reserved and malformed header names", async () => {
    for (const name of ["Authorization", "cookie", "HOST", "Transfer-Encoding", "bad name", ""]) {
      expect((await create({ ...valid, headerNames: [name] })).status).toBe(400);
    }
    expect((await create({ ...valid, headerNames: ["x".repeat(65)] })).status).toBe(400);
    expect((await create({ ...valid, headerNames: ["X-Tenant_1.v2~"] })).status).toBe(201);
  });

  it("trims model ids and refuses ones with spaces, control characters or unknown tags", async () => {
    const res = await create({
      ...valid,
      models: ["  gpt-4o  ", { id: " o3 ", capabilities: ["chat", "chat"] }],
    });
    expect(res.status).toBe(201);
    expect(((await res.json()) as { models: unknown }).models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
      { id: "o3", capabilities: ["chat", "chat"] },
    ]);
    for (const models of [
      ["gpt 4o"],
      ["gpt\u0007"],
      ["   "],
      ["x".repeat(257)],
      [{ id: "m", capabilities: ["telepathy"] }],
      [{ id: "m" }],
      [7],
    ]) {
      expect((await create({ ...valid, models })).status).toBe(400);
    }
  });

  it("drops extra keys from a model object", async () => {
    const res = await create({
      ...valid,
      models: [{ id: "m", capabilities: ["chat"], compactAtTokens: 50_000 }],
    });
    expect(((await res.json()) as { models: unknown }).models).toEqual([
      { id: "m", capabilities: ["chat"] },
    ]);
  });

  it("refuses base urls the SSRF guard refuses", async () => {
    for (const baseUrl of [
      "file:///etc/passwd",
      "http://user:pw@example.com/v1",
      "http://169.254.169.254/latest",
      "http://[fd00::1]/v1",
      "http://printer.local/v1",
      `https://example.com/${"a".repeat(2048)}`,
    ]) {
      expect((await create({ ...valid, baseUrl })).status).toBe(400);
    }
    expect((await create({ ...valid, baseUrl: "http://[::1]:11434" })).status).toBe(201);
  });

  it("rejects a model with no capabilities", async () => {
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "litellm",
        baseUrl: "https://litellm.example.com/v1",
        apiKind: "openai",
        models: [{ id: "gpt-4o", capabilities: [] }],
      }),
    });
    expect(res.status).toBe(400);
  });
});

describe("custom provider connection tests", () => {
  const API_KEY = "sk-test-0123456789abcdef";
  const TENANT = "tenant-secret-value";

  /** A fake proxy on loopback, saved as a provider with `API_KEY` and an `X-Tenant` header. */
  async function providerAt(
    handler: (req: Request) => Response | Promise<Response>,
    apiKind = "openai",
    { path = "/v1", models = ["m1"] as unknown[] } = {},
  ): Promise<string> {
    server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: handler });
    const res = await app.request("/api/custom-providers", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        name: "fake",
        baseUrl: `http://127.0.0.1:${server.port}${path}`,
        apiKind,
        models,
      }),
    });
    const { id } = (await res.json()) as { id: string };
    config.customProviderSecrets[id] = { apiKey: API_KEY, headers: { "X-Tenant": TENANT } };
    return id;
  }

  function post(path: string, body?: unknown): Promise<Response> {
    return Promise.resolve(
      app.request(path, {
        method: "POST",
        headers: jsonAuth,
        body: body === undefined ? undefined : JSON.stringify(body),
      }),
    );
  }

  it("lists the proxy's models using the saved credentials", async () => {
    const seen: Headers[] = [];
    const id = await providerAt((req) => {
      seen.push(req.headers);
      return Response.json({ data: [{ id: "m1" }, { id: "m2" }] });
    });
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      ok: boolean;
      models: string[];
    };
    expect(body.ok).toBe(true);
    expect(body.models).toEqual(["m1", "m2"]);
    expect(seen[0]?.get("authorization")).toBe(`Bearer ${API_KEY}`);
    expect(seen[0]?.get("x-tenant")).toBe(TENANT);
  });

  it("sends an Anthropic-kind provider's key as x-api-key", async () => {
    const seen: Headers[] = [];
    const id = await providerAt((req) => {
      seen.push(req.headers);
      return Response.json({ data: [{ id: "claude-x" }] });
    }, "anthropic");
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      models: string[];
    };
    expect(body.models).toEqual(["claude-x"]);
    expect(seen[0]?.get("x-api-key")).toBe(API_KEY);
    expect(seen[0]?.get("authorization")).toBeNull();
  });

  it("reports a refused model list as a failed test, with the status", async () => {
    const id = await providerAt(() => Response.json({ error: "bad key" }, { status: 401 }));
    const res = await post(`/api/custom-providers/${id}/test`);
    expect(res.status).toBe(200);
    const body = (await res.json()) as { ok: boolean; error: string; detail: string };
    expect(body.ok).toBe(false);
    expect(body.error).toContain("401");
    expect(body.detail).toContain("bad key");
  });

  it("sends a model one prompt through the chat path", async () => {
    const id = await providerAt(() =>
      Response.json({
        id: "resp_1",
        created_at: 0,
        model: "m1",
        object: "response",
        status: "completed",
        output: [
          {
            type: "message",
            id: "msg_1",
            role: "assistant",
            status: "completed",
            content: [{ type: "output_text", text: " OK ", annotations: [] }],
          },
        ],
        usage: { input_tokens: 1, output_tokens: 1, total_tokens: 2 },
      }),
    );
    const body = (await (
      await post(`/api/custom-providers/${id}/test-model`, { model: "m1" })
    ).json()) as { ok: boolean; reply: string };
    expect(body).toMatchObject({ ok: true, reply: "OK" });
  });

  it("reports a model the proxy rejects as a failed test", async () => {
    const id = await providerAt(() =>
      Response.json({ error: { message: "model not found" } }, { status: 404 }),
    );
    const body = (await (
      await post(`/api/custom-providers/${id}/test-model`, { model: "nope" })
    ).json()) as { ok: boolean; error: string };
    expect(body.ok).toBe(false);
    expect(body.error).toContain("model not found");
  });

  it("lists an Ollama server's models from /api/tags at the server root", async () => {
    const paths: string[] = [];
    const id = await providerAt(
      (req) => {
        paths.push(new URL(req.url).pathname);
        return Response.json({ models: [{ name: "llama3.2" }] });
      },
      "ollama",
      { path: "" },
    );
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      models: string[];
    };
    expect(paths).toEqual(["/api/tags"]);
    expect(body.models).toEqual(["llama3.2"]);
  });

  it("refuses to follow a redirect to another host, so the credentials stay put", async () => {
    let elsewhereHit = false;
    const elsewhere = Bun.serve({
      port: 0,
      hostname: "127.0.0.1",
      fetch: () => {
        elsewhereHit = true;
        return Response.json({ data: [] });
      },
    });
    try {
      const id = await providerAt(
        () =>
          new Response(null, {
            status: 302,
            headers: { location: `http://127.0.0.1:${elsewhere.port}/v1/models` },
          }),
      );
      const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
        ok: boolean;
        error: string;
      };
      expect(body.ok).toBe(false);
      expect(body.error).toContain("refused a redirect to another origin");
      expect(elsewhereHit).toBe(false);
    } finally {
      elsewhere.stop(true);
    }
  });

  it("follows a redirect on the same origin, keeping the credentials", async () => {
    const seen: { path: string; auth: string | null }[] = [];
    const id = await providerAt((req) => {
      const path = new URL(req.url).pathname;
      seen.push({ path, auth: req.headers.get("authorization") });
      if (path === "/v1/models") {
        return new Response(null, { status: 307, headers: { location: "/v2/models" } });
      }
      return Response.json({ data: [{ id: "moved" }] });
    });
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      ok: boolean;
      models: string[];
    };
    expect(body).toMatchObject({ ok: true, models: ["moved"] });
    expect(seen).toEqual([
      { path: "/v1/models", auth: `Bearer ${API_KEY}` },
      { path: "/v2/models", auth: `Bearer ${API_KEY}` },
    ]);
  });

  it("gives up after five redirects", async () => {
    let hits = 0;
    const id = await providerAt(() => {
      hits += 1;
      return new Response(null, { status: 302, headers: { location: `/v1/models?n=${hits}` } });
    });
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      ok: boolean;
      error: string;
    };
    expect(body.ok).toBe(false);
    expect(body.error).toBe("too many redirects");
    expect(hits).toBe(6);
  });

  it("reports a redirect with no Location", async () => {
    const id = await providerAt(() => new Response("moved", { status: 302 }));
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      ok: boolean;
      error: string;
      detail: string;
    };
    expect(body.ok).toBe(false);
    expect(body.error).toBe("The provider redirected without saying where (status 302)");
    expect(body.detail).toContain("body=moved");
  });

  it("asks for the model list once, at the base url without its trailing slashes", async () => {
    const paths: string[] = [];
    const id = await providerAt(
      (req) => {
        paths.push(new URL(req.url).pathname);
        return Response.json({ data: [{ id: "m1" }, { id: "" }, { name: "m2" }, { id: 7 }] });
      },
      "openai",
      { path: "/v1//" },
    );
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      models: string[];
    };
    expect(paths).toEqual(["/v1/models"]);
    expect(body.models).toEqual(["m1", "m2"]);
  });

  it("refuses a hand-edited base url the SSRF guard refuses, sending nothing", async () => {
    let hits = 0;
    const id = await providerAt(() => {
      hits += 1;
      return Response.json({ data: [] });
    });
    await withSection<Record<string, Record<string, unknown>>, void>("customProviders", (c) => ({
      next: { ...c, [id]: { ...c?.[id], baseUrl: "http://169.254.169.254/v1" } },
      result: undefined,
    }));
    const test = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      ok: boolean;
      error: string;
    };
    expect(test).toMatchObject({ ok: false, error: "refusing to reach a private address" });
    const model = (await (
      await post(`/api/custom-providers/${id}/test-model`, { model: "m1" })
    ).json()) as { ok: boolean; error: string };
    expect(model).toMatchObject({ ok: false, error: "refusing to reach a private address" });
    expect(hits).toBe(0);
  });

  it("fails, with the body, when the model list isn't JSON", async () => {
    const id = await providerAt(
      () => new Response("<html>Sign in</html>", { headers: { "content-type": "text/html" } }),
    );
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      ok: boolean;
      error: string;
      detail: string;
    };
    expect(body.ok).toBe(false);
    expect(body.error).toContain("wasn't JSON");
    expect(body.detail).toContain("Sign in");
  });

  it("fails when a 200 reply isn't a model list", async () => {
    const id = await providerAt(() => Response.json({ error: { message: "no such route" } }));
    const body = (await (await post(`/api/custom-providers/${id}/test`)).json()) as {
      ok: boolean;
      error: string;
    };
    expect(body.ok).toBe(false);
    expect(body.error).toContain("wasn't a model list");
  });

  it("scrubs the saved key and header values out of an echoed refusal", async () => {
    const id = await providerAt((req) =>
      Response.json(
        { error: `bad key ${API_KEY} for tenant ${req.headers.get("x-tenant")}` },
        { status: 401 },
      ),
    );
    const text = await (await post(`/api/custom-providers/${id}/test`)).text();
    expect(text).toContain("bad key");
    expect(text).not.toContain(API_KEY);
    expect(text).not.toContain(TENANT);
  });

  it("tests a model tagged reasoning with an effort", async () => {
    const bodies: Record<string, unknown>[] = [];
    const id = await providerAt(
      async (req) => {
        bodies.push((await req.json()) as Record<string, unknown>);
        return Response.json({
          id: "resp_1",
          created_at: 0,
          model: "m1",
          object: "response",
          status: "completed",
          output: [
            {
              type: "message",
              id: "msg_1",
              role: "assistant",
              status: "completed",
              content: [{ type: "output_text", text: "OK", annotations: [] }],
            },
          ],
          usage: { input_tokens: 1, output_tokens: 1, total_tokens: 2 },
        });
      },
      "openai",
      { models: [{ id: "m1", capabilities: ["chat", "reasoning"] }] },
    );
    await post(`/api/custom-providers/${id}/test-model`, { model: "m1" });
    expect((bodies[0]?.reasoning as { effort?: string } | undefined)?.effort).toBe("low");
  });

  it("rejects a test-model request with no usable model id", async () => {
    const id = await providerAt(() => Response.json({}));
    expect((await post(`/api/custom-providers/${id}/test-model`, {})).status).toBe(400);
    expect((await post(`/api/custom-providers/${id}/test-model`, { model: "a b" })).status).toBe(
      400,
    );
  });

  it("answers 404 for an unknown provider", async () => {
    expect((await post("/api/custom-providers/missing/test")).status).toBe(404);
    expect((await post("/api/custom-providers/missing/test-model", { model: "m" })).status).toBe(
      404,
    );
  });
});
