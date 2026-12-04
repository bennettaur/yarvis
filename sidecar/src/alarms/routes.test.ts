import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import postgres from "postgres";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";

// The route contract server/crates/yarvis-server/tests/app/alarms.rs checks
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

type Alarm = {
  id: string;
  label: string;
  fireAtMs: number;
  sound: boolean;
  meetLink: string | null;
  status: string;
  source: string;
};

const MISSING = "00000000-0000-4000-8000-000000000000";

async function post(path: string, body?: unknown): Promise<Response> {
  return app.request(`/api/alarms${path}`, {
    method: "POST",
    headers: jsonAuth,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
}

async function create(body: Record<string, unknown>): Promise<Alarm> {
  const res = await post("", body);
  expect(res.status).toBe(201);
  return (await res.json()) as Alarm;
}

/** Marks every alarm due as fired, as the scheduler would. */
async function ringDue(): Promise<void> {
  await sql`UPDATE alarms SET status = 'fired' WHERE status = 'scheduled' AND fire_at <= now()`;
}

beforeEach(async () => {
  await sql`TRUNCATE alarms`;
});

afterAll(async () => {
  await sql.end();
});

describe("alarm routes", () => {
  it("creates an alarm from the app, ringing with sound by default", async () => {
    const fireAtMs = Date.now() + 60_000;
    const alarm = await create({ label: "  Tea  ", fireAtMs });

    expect(alarm).toMatchObject({
      label: "Tea",
      fireAtMs,
      sound: true,
      meetLink: null,
      status: "scheduled",
      source: "app",
    });
    expect(alarm.id).toMatch(/^[0-9a-f-]{36}$/);
  });

  it("keeps a meeting link and a silent alarm", async () => {
    const alarm = await create({
      label: "Standup",
      fireAtMs: Date.now() + 60_000,
      sound: false,
      meetLink: "https://meet.google.com/abc",
    });
    expect(alarm.sound).toBe(false);
    expect(alarm.meetLink).toBe("https://meet.google.com/abc");
  });

  it("lists alarms in the order they were made", async () => {
    await create({ label: "first", fireAtMs: Date.now() + 120_000 });
    await create({ label: "second", fireAtMs: Date.now() + 60_000 });

    const res = await app.request("/api/alarms", { headers: jsonAuth });
    expect(res.status).toBe(200);
    expect(((await res.json()) as Alarm[]).map((a) => a.label)).toEqual(["first", "second"]);
  });

  it("refuses an alarm it can't ring", async () => {
    const at = Date.now() + 60_000;
    for (const body of [
      { label: "", fireAtMs: at },
      { label: "   ", fireAtMs: at },
      { label: "x".repeat(301), fireAtMs: at },
      { label: "a", fireAtMs: 0 },
      { label: "a", fireAtMs: 1.5 },
      { label: "a" },
      { label: "a", fireAtMs: at, sound: "yes" },
      { label: "a", fireAtMs: at, meetLink: "javascript:alert(1)" },
      { label: "a", fireAtMs: at, meetLink: "not a url" },
      { label: "a", fireAtMs: at, meetLink: `https://x.example/${"a".repeat(2000)}` },
    ]) {
      const res = await post("", body);
      expect(res.status, JSON.stringify(body)).toBe(400);
      expect(typeof ((await res.json()) as { error: unknown }).error).toBe("string");
    }
    expect((await post("", undefined)).status).toBe(400);
    expect(await sql`SELECT id FROM alarms`).toHaveLength(0);
  });

  it("acknowledges a ringing alarm, once", async () => {
    const alarm = await create({ label: "a", fireAtMs: Date.now() - 1000 });
    await ringDue();

    const res = await post(`/${alarm.id}/acknowledge`);
    expect(res.status).toBe(200);
    expect(((await res.json()) as Alarm).status).toBe("acknowledged");

    const again = await post(`/${alarm.id}/acknowledge`);
    expect(again.status).toBe(409);
    expect(await again.json()).toEqual({ error: "the alarm is already acknowledged" });
  });

  it("won't acknowledge or snooze an alarm that hasn't rung", async () => {
    const alarm = await create({ label: "a", fireAtMs: Date.now() + 60_000 });

    const ack = await post(`/${alarm.id}/acknowledge`);
    expect(ack.status).toBe(409);
    expect(await ack.json()).toEqual({ error: "the alarm is already scheduled" });
    expect((await post(`/${alarm.id}/snooze`, { minutes: 5 })).status).toBe(409);
  });

  it("cancels a scheduled alarm, and not twice", async () => {
    const alarm = await create({ label: "a", fireAtMs: Date.now() + 60_000 });

    const res = await post(`/${alarm.id}/cancel`);
    expect(res.status).toBe(200);
    expect(((await res.json()) as Alarm).status).toBe("cancelled");
    expect((await post(`/${alarm.id}/cancel`)).status).toBe(409);
  });

  it("snoozes a ringing alarm back onto the schedule", async () => {
    const alarm = await create({ label: "a", fireAtMs: Date.now() - 1000 });
    await ringDue();

    const before = Date.now();
    const res = await post(`/${alarm.id}/snooze`, { minutes: 10 });
    expect(res.status).toBe(200);
    const snoozed = (await res.json()) as Alarm;
    expect(snoozed.status).toBe("scheduled");
    expect(snoozed.fireAtMs).toBeGreaterThanOrEqual(before + 10 * 60_000);
    expect(snoozed.fireAtMs).toBeLessThan(before + 11 * 60_000);
  });

  it("checks the snooze length before the alarm", async () => {
    for (const minutes of [0, 1441, 1.5, "5"]) {
      expect((await post(`/${MISSING}/snooze`, { minutes })).status).toBe(400);
    }
    expect((await post("/not-a-uuid/snooze", {})).status).toBe(400);
  });

  it("answers 404 for an alarm that doesn't exist", async () => {
    for (const path of [
      `/${MISSING}/acknowledge`,
      `/${MISSING}/cancel`,
      "/not-a-uuid/acknowledge",
      "/not-a-uuid/cancel",
    ]) {
      const res = await post(path);
      expect(res.status, path).toBe(404);
      expect(await res.json()).toEqual({ error: "no alarm with that id" });
    }
    const snooze = await post("/not-a-uuid/snooze", { minutes: 5 });
    expect(snooze.status).toBe(404);
    expect((await post(`/${MISSING}/snooze`, { minutes: 5 })).status).toBe(404);
  });

  it("streams a change when an alarm is made", async () => {
    const controller = new AbortController();
    const res = await app.request("/api/alarms/stream", {
      headers: jsonAuth,
      signal: controller.signal,
    });
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toContain("text/event-stream");
    const reader = (res.body as ReadableStream<Uint8Array>).getReader();
    try {
      await create({ label: "a", fireAtMs: Date.now() + 60_000 });
      const decoder = new TextDecoder();
      let text = "";
      while (!text.includes("\n\n")) {
        const { value, done } = await reader.read();
        if (done) break;
        text += decoder.decode(value);
      }
      expect(text).toContain('data: {"type":"changed"}');
    } finally {
      controller.abort();
      await reader.cancel().catch(() => {});
    }
  });

  it("answers 503 without a database", async () => {
    const bare = createApp({ ...config, databaseUrl: undefined });
    const res = await bare.request("/api/alarms", { headers: jsonAuth });
    expect(res.status).toBe(503);
  });
});
