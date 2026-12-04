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

async function createEntry(body: Record<string, unknown>): Promise<Response> {
  return app.request("/api/clipboard/entries", {
    method: "POST",
    headers: jsonAuth,
    body: JSON.stringify(body),
  });
}

beforeEach(async () => {
  await sql`TRUNCATE clipboard_entries RESTART IDENTITY CASCADE`;
});

afterAll(async () => {
  await sql.end();
});

describe("clipboard routes", () => {
  it("requires authentication", async () => {
    expect((await app.request("/api/clipboard/entries")).status).toBe(401);
    expect(
      (
        await app.request("/api/clipboard/scan", {
          method: "POST",
          body: JSON.stringify({ items: [] }),
        })
      ).status,
    ).toBe(401);
  });

  it("creates and lists entries", async () => {
    const create = await createEntry({
      label: "Staging identity",
      content: "3f8a1c22-9b4e-4d2f-8a6c-1e5b7d9f0a31",
      tags: ["staging"],
    });
    expect(create.status).toBe(201);

    const list = await app.request("/api/clipboard/entries", { headers: auth });
    expect(((await list.json()) as unknown[]).length).toBe(1);
  });

  it("narrows the list by query", async () => {
    await createEntry({ label: "Staging identity", content: "abc-123" });
    await createEntry({ label: "Pods", content: "kubectl get pods" });

    const list = await app.request("/api/clipboard/entries?query=kubectl", { headers: auth });
    const entries = (await list.json()) as Array<{ label: string }>;
    expect(entries.map((e) => e.label)).toEqual(["Pods"]);
  });

  it("rejects an invalid create body", async () => {
    const res = await createEntry({ content: "no label" });
    expect(res.status).toBe(400);
  });

  it("refuses a credential with 422 and names the pattern", async () => {
    const res = await createEntry({
      label: "prod key",
      content: "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    });
    expect(res.status).toBe(422);
    const body = (await res.json()) as { error: string; secret: { kind: string } };
    expect(body.secret.kind).toBe("github-token");
    // The refusal must not echo the credential back to the caller.
    expect(body.error).not.toContain("ghp_");
  });

  it("updates, marks used, and deletes an entry", async () => {
    const created = (await (
      await createEntry({ label: "Pods", content: "kubectl get pods" })
    ).json()) as {
      id: string;
    };

    const patch = await app.request(`/api/clipboard/entries/${created.id}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ pinned: true }),
    });
    expect(((await patch.json()) as { pinned: boolean }).pinned).toBe(true);

    const used = await app.request(`/api/clipboard/entries/${created.id}/used`, {
      method: "POST",
      headers: auth,
    });
    expect(((await used.json()) as { useCount: number }).useCount).toBe(1);

    const del = await app.request(`/api/clipboard/entries/${created.id}`, {
      method: "DELETE",
      headers: auth,
    });
    expect(del.status).toBe(200);

    const list = await app.request("/api/clipboard/entries", { headers: auth });
    expect((await list.json()) as unknown[]).toBeEmpty();
  });

  it("404s on an unknown entry", async () => {
    const missing = "3f8a1c22-9b4e-4d2f-8a6c-1e5b7d9f0a31";
    const res = await app.request(`/api/clipboard/entries/${missing}`, {
      method: "DELETE",
      headers: auth,
    });
    expect(res.status).toBe(404);
  });

  it("scans a batch of clipboard history without storing it", async () => {
    const res = await app.request("/api/clipboard/scan", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({
        items: [
          { id: "1", text: "kubectl get pods" },
          { id: "2", text: "AKIAIOSFODNN7EXAMPLE" },
        ],
      }),
    });
    const body = (await res.json()) as {
      flagged: Array<{ id: string; kind: string; reason: string }>;
    };
    expect(body.flagged).toEqual([
      { id: "2", kind: "aws-access-key-id", reason: "looks like an AWS access key id" },
    ]);

    const list = await app.request("/api/clipboard/entries", { headers: auth });
    expect((await list.json()) as unknown[]).toBeEmpty();
  });

  it("rejects entries that break the length limits", async () => {
    expect((await createEntry({ label: "", content: "x" })).status).toBe(400);
    expect((await createEntry({ label: "x", content: "" })).status).toBe(400);
    expect((await createEntry({ label: "x".repeat(201), content: "x" })).status).toBe(400);
    expect((await createEntry({ label: "x", content: "x".repeat(8001) })).status).toBe(400);
    expect((await createEntry({ label: "x", content: "x", tags: ["t".repeat(41)] })).status).toBe(
      400,
    );
    expect(
      (await createEntry({ label: "x", content: "x", tags: Array(21).fill("t") })).status,
    ).toBe(400);
    expect((await createEntry({ label: "x".repeat(200), content: "x".repeat(8000) })).status).toBe(
      201,
    );
  });

  it("rejects a list query that breaks its limits", async () => {
    for (const q of ["limit=0", "limit=501", "limit=1.5", "limit=abc", "limit="]) {
      const res = await app.request(`/api/clipboard/entries?${q}`, { headers: auth });
      expect(res.status).toBe(400);
    }
    const tooLong = await app.request(`/api/clipboard/entries?query=${"q".repeat(201)}`, {
      headers: auth,
    });
    expect(tooLong.status).toBe(400);
  });

  it("caps the list at the requested limit", async () => {
    await createEntry({ label: "One", content: "one" });
    await createEntry({ label: "Two", content: "two" });
    const list = await app.request("/api/clipboard/entries?limit=1", { headers: auth });
    expect(((await list.json()) as unknown[]).length).toBe(1);
  });

  it("returns the entry's fields in camelCase with its normalized tags", async () => {
    const res = await createEntry({ label: "Pods", content: "kubectl get pods", tags: [" K8s "] });
    const entry = (await res.json()) as Record<string, unknown>;
    expect(Object.keys(entry).sort()).toEqual([
      "content",
      "createdAt",
      "id",
      "label",
      "lastUsedAt",
      "pinned",
      "tags",
      "updatedAt",
      "useCount",
    ]);
    expect(entry.tags).toEqual(["k8s"]);
    expect(entry.lastUsedAt).toBeNull();
  });

  it("refuses an edit that makes an entry a credential with 422", async () => {
    const created = (await (await createEntry({ label: "Notes", content: "nothing" })).json()) as {
      id: string;
    };
    const res = await app.request(`/api/clipboard/entries/${created.id}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ content: "postgres://yarvis:hunter2@localhost:5432/db" }),
    });
    expect(res.status).toBe(422);
    const body = (await res.json()) as { error: string; secret: { kind: string } };
    expect(body.secret.kind).toBe("credential-url");
    expect(body.error).not.toContain("hunter2");
  });

  it("404s when updating or marking an unknown entry", async () => {
    const missing = "3f8a1c22-9b4e-4d2f-8a6c-1e5b7d9f0a31";
    const patch = await app.request(`/api/clipboard/entries/${missing}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ pinned: true }),
    });
    expect(patch.status).toBe(404);
    const used = await app.request(`/api/clipboard/entries/${missing}/used`, {
      method: "POST",
      headers: auth,
    });
    expect(used.status).toBe(404);
  });

  it("rejects an invalid update body and an invalid scan body", async () => {
    const created = (await (await createEntry({ label: "Notes", content: "nothing" })).json()) as {
      id: string;
    };
    const patch = await app.request(`/api/clipboard/entries/${created.id}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({ label: "" }),
    });
    expect(patch.status).toBe(400);
    for (const body of [
      "not json",
      JSON.stringify({}),
      JSON.stringify({ items: [{ id: "", text: "x" }] }),
      JSON.stringify({ items: [{ id: "1" }] }),
      JSON.stringify({ items: Array.from({ length: 501 }, (_, i) => ({ id: `${i}`, text: "x" })) }),
    ]) {
      const res = await app.request("/api/clipboard/scan", {
        method: "POST",
        headers: jsonAuth,
        body,
      });
      expect(res.status).toBe(400);
    }
  });

  it("rejects null and mistyped optional fields", async () => {
    const base = { label: "x", content: "x" };
    expect((await createEntry({ ...base, tags: null })).status).toBe(400);
    expect((await createEntry({ ...base, pinned: "yes" })).status).toBe(400);
    expect((await createEntry({ ...base, pinned: null })).status).toBe(400);
  });

  it("counts lengths in code points", async () => {
    // One code point but two UTF-16 units: zod 4's `.max()` counts it once.
    const ok = await createEntry({
      label: "😀".repeat(200),
      content: "😀".repeat(8000),
      tags: ["😀".repeat(40)],
    });
    expect(ok.status).toBe(201);
    expect((await createEntry({ label: "😀".repeat(201), content: "x" })).status).toBe(400);
  });

  it("accepts the list query shapes that parse as a limit", async () => {
    for (const q of ["limit=500", "limit=1e2", "limit=%205%20", "query="]) {
      const res = await app.request(`/api/clipboard/entries?${q}`, { headers: auth });
      expect(res.status).toBe(200);
    }
  });

  it("answers 400 to a body that is not JSON", async () => {
    const created = (await (await createEntry({ label: "Notes", content: "nothing" })).json()) as {
      id: string;
    };
    for (const [method, path] of [
      ["POST", "/api/clipboard/entries"],
      ["PATCH", `/api/clipboard/entries/${created.id}`],
    ] as const) {
      const res = await app.request(path, { method, headers: jsonAuth, body: "not json" });
      expect(res.status).toBe(400);
    }
  });

  it("treats an empty patch as an update that changes nothing but updatedAt", async () => {
    const created = (await (
      await createEntry({ label: "Pods", content: "kubectl", tags: ["k8s"], pinned: true })
    ).json()) as Record<string, unknown>;
    const res = await app.request(`/api/clipboard/entries/${created.id}`, {
      method: "PATCH",
      headers: jsonAuth,
      body: JSON.stringify({}),
    });
    expect(res.status).toBe(200);
    const patched = (await res.json()) as Record<string, unknown>;
    for (const field of ["id", "label", "content", "tags", "pinned", "useCount", "createdAt"]) {
      expect(patched[field]).toEqual(created[field]);
    }
    expect(String(patched.updatedAt) >= String(created.updatedAt)).toBe(true);
  });

  it("serves the scan route with no database configured", async () => {
    const dbless = createApp({ ...config, databaseUrl: undefined });
    const res = await dbless.request("/api/clipboard/scan", {
      method: "POST",
      headers: jsonAuth,
      body: JSON.stringify({ items: [{ id: "1", text: "AKIAIOSFODNN7EXAMPLE" }] }),
    });
    expect(res.status).toBe(200);
    expect((await dbless.request("/api/clipboard/entries", { headers: auth })).status).toBe(503);
  });
});
