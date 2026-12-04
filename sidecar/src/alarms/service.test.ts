import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { drizzle } from "drizzle-orm/postgres-js";
import postgres from "postgres";
import { releaseAlarm } from "../core/controlClient.ts";
import * as schema from "../db/schema.ts";
import { subscribe } from "./hub.ts";
import {
  acknowledgeAlarm,
  cancelAlarm,
  createAlarm,
  findMeetingAlarm,
  getAlarm,
  isAlarmChangeError,
  listPendingAlarms,
  snoozeAlarm,
} from "./service.ts";

const url = process.env.TEST_DATABASE_URL ?? "postgres://localhost:5432/yarvis_test";
const sql = postgres(url, { max: 1 });
const db = drizzle(sql, { schema });

const inMinutes = (m: number) => new Date(Date.now() + m * 60_000);

/** A row from a status change that is expected to succeed. */
function changed(result: Awaited<ReturnType<typeof acknowledgeAlarm>>): schema.AlarmRow {
  if (isAlarmChangeError(result)) throw new Error(`expected a row, got ${result.error}`);
  return result;
}

/** Marks every due alarm fired, as yarvis-server's scheduler does. */
async function ringDue(): Promise<void> {
  await sql`UPDATE alarms SET status = 'fired' WHERE status = 'scheduled' AND fire_at <= now()`;
}

beforeEach(async () => {
  await sql`TRUNCATE alarms`;
});

afterAll(async () => {
  await sql.end();
});

describe("alarm service", () => {
  it("puts a snoozed alarm back on the schedule", async () => {
    const alarm = await createAlarm(db, { label: "a", fireAt: inMinutes(-1), source: "app" });
    await ringDue();

    const snoozed = changed(await snoozeAlarm(db, alarm.id, 5));

    expect(snoozed.status).toBe("scheduled");
    expect(snoozed.fireAt.getTime()).toBeGreaterThan(inMinutes(4).getTime());
  });

  it("reports an alarm that doesn't exist", async () => {
    expect(await acknowledgeAlarm(db, "00000000-0000-4000-8000-000000000000")).toEqual({
      error: "not-found",
    });
  });

  it("won't bring back an alarm the user already dealt with", async () => {
    const alarm = await createAlarm(db, { label: "a", fireAt: inMinutes(-1), source: "app" });
    await ringDue();
    changed(await cancelAlarm(db, alarm.id));

    // A stale overlay's snooze or acknowledge, after a cancel in another window.
    expect(await snoozeAlarm(db, alarm.id, 5)).toEqual({ error: "conflict", status: "cancelled" });
    expect(await acknowledgeAlarm(db, alarm.id)).toEqual({
      error: "conflict",
      status: "cancelled",
    });
    expect((await getAlarm(db, alarm.id))?.status).toBe("cancelled");
  });

  it("only snoozes or acknowledges an alarm that is ringing", async () => {
    const alarm = await createAlarm(db, { label: "a", fireAt: inMinutes(5), source: "app" });

    expect(await snoozeAlarm(db, alarm.id, 5)).toEqual({ error: "conflict", status: "scheduled" });
    expect(await acknowledgeAlarm(db, alarm.id)).toEqual({
      error: "conflict",
      status: "scheduled",
    });
    expect(changed(await cancelAlarm(db, alarm.id)).status).toBe("cancelled");
  });

  it("matches a meeting alarm by label and a near fire time", async () => {
    const fireAt = inMinutes(30);
    await createAlarm(db, { label: "Meeting: Standup", fireAt, source: "app" });

    expect(
      await findMeetingAlarm(db, "Meeting: Standup", new Date(fireAt.getTime() + 30_000)),
    ).not.toBeNull();
    expect(await findMeetingAlarm(db, "Meeting: Standup", inMinutes(60))).toBeNull();
    expect(await findMeetingAlarm(db, "Meeting: Retro", fireAt)).toBeNull();
  });

  it("still matches a meeting alarm the user cancelled", async () => {
    const fireAt = inMinutes(30);
    const alarm = await createAlarm(db, { label: "Meeting: Standup", fireAt, source: "app" });
    changed(await cancelAlarm(db, alarm.id));

    expect((await findMeetingAlarm(db, "Meeting: Standup", fireAt))?.id).toBe(alarm.id);
  });

  it("lists pending alarms soonest first", async () => {
    await createAlarm(db, { label: "later", fireAt: inMinutes(20), source: "app" });
    await createAlarm(db, { label: "sooner", fireAt: inMinutes(5), source: "chat" });
    const done = await createAlarm(db, { label: "done", fireAt: inMinutes(1), source: "app" });
    await cancelAlarm(db, done.id);

    expect((await listPendingAlarms(db)).map((a) => a.label)).toEqual(["sooner", "later"]);
  });

  it("tells listeners when the list changes", async () => {
    let changes = 0;
    const unsubscribe = subscribe((e) => {
      if (e.type === "changed") changes++;
    });
    try {
      const alarm = await createAlarm(db, { label: "a", fireAt: inMinutes(5), source: "app" });
      await cancelAlarm(db, alarm.id);
    } finally {
      unsubscribe();
    }
    expect(changes).toBe(2);
  });
});

describe("alarms on the core", () => {
  const requests: { method: string; params: Record<string, unknown> }[] = [];
  let dir: string;
  let server: net.Server;
  const connections = new Set<net.Socket>();
  const previous = process.env.YARVIS_CORE_SOCK;

  // A stand-in for the Rust core's control socket: records each request and replies ok.
  beforeEach(async () => {
    requests.length = 0;
    dir = mkdtempSync(join(tmpdir(), "yac-"));
    const path = join(dir, "core.sock");
    server = net.createServer((conn) => {
      connections.add(conn);
      conn.on("close", () => connections.delete(conn));
      let buffer = "";
      conn.setEncoding("utf8");
      conn.on("data", (chunk: string) => {
        buffer += chunk;
        let idx = buffer.indexOf("\n");
        while (idx >= 0) {
          const msg = JSON.parse(buffer.slice(0, idx));
          buffer = buffer.slice(idx + 1);
          idx = buffer.indexOf("\n");
          requests.push({ method: msg.method, params: msg.params });
          conn.write(`${JSON.stringify({ id: msg.id, ok: true })}\n`);
        }
      });
    });
    await new Promise<void>((resolve) => server.listen(path, resolve));
    process.env.YARVIS_CORE_SOCK = path;
  });

  afterEach(async () => {
    if (previous === undefined) delete process.env.YARVIS_CORE_SOCK;
    else process.env.YARVIS_CORE_SOCK = previous;
    for (const conn of connections) conn.destroy();
    await new Promise<void>((resolve) => server.close(() => resolve()));
    rmSync(dir, { recursive: true, force: true });
  });

  it("asks the core to stop a ringing alarm once the user deals with it", async () => {
    const alarm = await createAlarm(db, { label: "Standup", fireAt: inMinutes(-1), source: "app" });
    await ringDue();

    changed(await acknowledgeAlarm(db, alarm.id));

    expect(requests).toEqual([{ method: "alarm.release", params: { id: alarm.id } }]);
  });

  it("reaches the core once its socket is set, after a call made without one failed", async () => {
    const path = process.env.YARVIS_CORE_SOCK;
    delete process.env.YARVIS_CORE_SOCK;
    await expect(releaseAlarm("a")).rejects.toThrow("YARVIS_CORE_SOCK is not set");
    process.env.YARVIS_CORE_SOCK = path;

    await releaseAlarm("a");

    expect(requests).toEqual([{ method: "alarm.release", params: { id: "a" } }]);
  });

  it("doesn't ask the core about a change that didn't happen", async () => {
    const alarm = await createAlarm(db, { label: "a", fireAt: inMinutes(5), source: "app" });

    await snoozeAlarm(db, alarm.id, 5);

    expect(requests).toEqual([]);
  });
});
