import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import postgres from "postgres";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";
import { CALENDAR_SCOPE } from "./client.ts";

// The calendar routes and the OAuth callback against a real database and a
// local stand-in for Google. server/crates/yarvis-server/tests/app/google.rs
// checks the same contract against the Rust port.

const url = process.env.TEST_DATABASE_URL ?? "postgres://localhost:5432/yarvis_test";
const sql = postgres(url, { max: 1 });

type Seen = {
  method: string;
  path: string;
  query: URLSearchParams;
  auth: string | null;
  body: string;
};
const seen: Seen[] = [];
/** What the fake answers next, by path; a number is an error status. */
let replies: Record<string, unknown> = {};

const google = Bun.serve({
  port: 0,
  hostname: "127.0.0.1",
  async fetch(req) {
    const u = new URL(req.url);
    seen.push({
      method: req.method,
      path: u.pathname,
      query: u.searchParams,
      auth: req.headers.get("authorization"),
      body: await req.text(),
    });
    const reply = replies[`${req.method} ${u.pathname}`];
    if (reply === undefined) return new Response("not found", { status: 404 });
    if (typeof reply === "number") return new Response("nope", { status: reply });
    return Response.json(reply);
  },
});
const base = `http://127.0.0.1:${google.port}`;

const config: Config = {
  port: 4321,
  token: "test-token",
  tokenGenerated: false,
  attentionToken: "test-attention-token",
  mcpToken: "test-mcp-token",
  allowedOrigins: null,
  databaseUrl: url,
  workspacesRoot: "/tmp/yarvis-test-workspaces",
  secrets: { googleClientId: "cid", googleClientSecret: "csecret" },
  customProviderSecrets: {},
  mcpSecrets: {},
  embeddingsSecrets: { headers: {} },
  telegram: { allowedChatIds: [], otpWindowMinutes: 120 },
  endpoints: { googleToken: `${base}/token`, googleCalendar: `${base}/calendar/v3` },
};
const app = createApp(config);
const unconfigured = createApp({ ...config, secrets: {} });
const auth = { Authorization: "Bearer test-token", "Content-Type": "application/json" };

const EVENTS_PATH = "/calendar/v3/calendars/primary/events";
const standup = {
  id: "e1",
  summary: "Standup",
  start: { dateTime: "2026-05-25T09:00:00Z" },
  end: { dateTime: "2026-05-25T09:15:00Z" },
  hangoutLink: "https://meet.google.com/abc",
};

async function connect(
  opts: { scope?: string; expiresInMs?: number; refresh?: string | null } = {},
) {
  await sql`
    INSERT INTO google_tokens (access_token, refresh_token, scope, expires_at)
    VALUES ('stored-at', ${opts.refresh === undefined ? "stored-rt" : opts.refresh},
            ${opts.scope ?? CALENDAR_SCOPE},
            ${new Date(Date.now() + (opts.expiresInMs ?? 3_600_000))})`;
}

async function json(res: Response): Promise<any> {
  return res.json();
}

beforeEach(async () => {
  await sql`TRUNCATE google_tokens, events RESTART IDENTITY CASCADE`;
  seen.length = 0;
  replies = {};
});

afterAll(async () => {
  google.stop(true);
  await sql.end();
});

describe("calendar status", () => {
  it("reports an integration with no credentials and no connection", async () => {
    const res = await unconfigured.request("/api/calendar/status", { headers: auth });
    expect(await json(res)).toEqual({
      configured: false,
      connected: false,
      scope: null,
      canCreateEvents: false,
    });
  });

  it("reports a connection that can create events", async () => {
    await connect();
    const res = await app.request("/api/calendar/status", { headers: auth });
    expect(await json(res)).toEqual({
      configured: true,
      connected: true,
      scope: CALENDAR_SCOPE,
      canCreateEvents: true,
    });
  });

  it("reports a read-only grant as unable to create events", async () => {
    const readonly = "https://www.googleapis.com/auth/calendar.readonly";
    await connect({ scope: readonly });
    const body = await json(await app.request("/api/calendar/status", { headers: auth }));
    expect(body.canCreateEvents).toBe(false);
    expect(body.scope).toBe(readonly);
  });
});

describe("calendar auth url", () => {
  it("needs a client id", async () => {
    const res = await unconfigured.request("/api/calendar/auth-url", { headers: auth });
    expect(res.status).toBe(400);
    expect(await json(res)).toEqual({ error: "google oauth not configured" });
  });

  it("asks for offline access to the calendar with a fresh state", async () => {
    const first = new URL(
      (await json(await app.request("/api/calendar/auth-url", { headers: auth }))).url,
    );
    const second = new URL(
      (await json(await app.request("/api/calendar/auth-url", { headers: auth }))).url,
    );
    expect(first.origin + first.pathname).toBe("https://accounts.google.com/o/oauth2/v2/auth");
    expect(first.searchParams.get("client_id")).toBe("cid");
    expect(first.searchParams.get("response_type")).toBe("code");
    expect(first.searchParams.get("scope")).toBe(CALENDAR_SCOPE);
    expect(first.searchParams.get("access_type")).toBe("offline");
    expect(first.searchParams.get("prompt")).toBe("consent");
    expect(first.searchParams.get("state")).toMatch(/^[0-9a-f]{32}$/);
    expect(first.searchParams.get("state")).not.toBe(second.searchParams.get("state"));
  });
});

describe("listing calendar events", () => {
  it("needs the integration configured", async () => {
    const res = await unconfigured.request("/api/calendar/events", { headers: auth });
    expect(res.status).toBe(400);
  });

  it("answers 502 while the calendar isn't connected", async () => {
    const res = await app.request("/api/calendar/events", { headers: auth });
    expect(res.status).toBe(502);
    expect(await json(res)).toEqual({ error: "google calendar not connected" });
  });

  it("lists events with the stored token and the requested range", async () => {
    await connect();
    replies[`GET ${EVENTS_PATH}`] = { items: [standup] };
    const res = await app.request(
      "/api/calendar/events?timeMin=2026-05-25T00:00:00.000Z&timeMax=2026-05-26T00:00:00.000Z&max=50",
      { headers: auth },
    );
    expect(res.status).toBe(200);
    const events = await json(res);
    expect(events).toEqual([
      {
        id: "e1",
        title: "Standup",
        start: "2026-05-25T09:00:00Z",
        end: "2026-05-25T09:15:00Z",
        allDay: false,
        location: null,
        meetLink: "https://meet.google.com/abc",
        htmlLink: null,
        response: null,
        optional: false,
        attachments: [],
      },
    ]);
    const call = seen.at(-1) as Seen;
    expect(call.auth).toBe("Bearer stored-at");
    expect(call.query.get("timeMin")).toBe("2026-05-25T00:00:00.000Z");
    expect(call.query.get("timeMax")).toBe("2026-05-26T00:00:00.000Z");
    expect(call.query.get("maxResults")).toBe("50");
    expect(call.query.get("singleEvents")).toBe("true");
    expect(call.query.get("orderBy")).toBe("startTime");
  });

  it("bounds the page size", async () => {
    await connect();
    replies[`GET ${EVENTS_PATH}`] = { items: [] };
    for (const [max, sent] of [
      ["1000", "250"],
      ["0", "1"],
      ["abc", "20"],
      ["7.9", "7"],
    ]) {
      await app.request(`/api/calendar/events?max=${max}`, { headers: auth });
      expect(seen.at(-1)?.query.get("maxResults"), max).toBe(sent as string);
    }
    await app.request("/api/calendar/events", { headers: auth });
    expect(seen.at(-1)?.query.get("maxResults")).toBe("20");
  });

  it("refreshes an expired token first and keeps the refresh token", async () => {
    await connect({ expiresInMs: -1000 });
    replies["POST /token"] = { access_token: "new-at", expires_in: 3600 };
    replies[`GET ${EVENTS_PATH}`] = { items: [] };

    const res = await app.request("/api/calendar/events", { headers: auth });
    expect(res.status).toBe(200);
    const refresh = seen.find((s) => s.path === "/token") as Seen;
    const form = new URLSearchParams(refresh.body);
    expect(form.get("grant_type")).toBe("refresh_token");
    expect(form.get("refresh_token")).toBe("stored-rt");
    expect(form.get("client_id")).toBe("cid");
    expect(form.get("client_secret")).toBe("csecret");
    expect(seen.at(-1)?.auth).toBe("Bearer new-at");
    const [row] = await sql`SELECT access_token, refresh_token FROM google_tokens`;
    expect(row).toEqual({ access_token: "new-at", refresh_token: "stored-rt" });
  });

  it("answers 502 when Google refuses", async () => {
    await connect();
    replies[`GET ${EVENTS_PATH}`] = 500;
    const res = await app.request("/api/calendar/events", { headers: auth });
    expect(res.status).toBe(502);
    expect(await json(res)).toEqual({ error: "google calendar events -> 500" });
  });
});

describe("creating calendar events", () => {
  const event = {
    title: "Planning",
    start: "2026-05-25T10:00:00Z",
    end: "2026-05-25T11:00:00Z",
  };
  const create = (body: unknown, client = app) =>
    client.request("/api/calendar/events", {
      method: "POST",
      headers: auth,
      body: JSON.stringify(body),
    });

  it("refuses a malformed event", async () => {
    await connect();
    for (const body of [
      { ...event, title: "" },
      { ...event, start: "garbage" },
      { ...event, attendees: ["not-an-email"] },
      { ...event, attendees: Array.from({ length: 26 }, (_, i) => `p${i}@x.example`) },
      { ...event, description: "d".repeat(4001) },
    ]) {
      expect((await create(body)).status, JSON.stringify(body)).toBe(400);
    }
    expect(seen).toHaveLength(0);
  });

  it("needs a connection that can create events", async () => {
    expect((await create(event, unconfigured)).status).toBe(400);
    const notConnected = await create(event);
    expect(notConnected.status).toBe(400);
    expect(await json(notConnected)).toEqual({ error: "calendar not connected" });

    await connect({ scope: "https://www.googleapis.com/auth/calendar.readonly" });
    const readonly = await create(event);
    expect(readonly.status).toBe(403);
    expect(seen).toHaveLength(0);
  });

  it("creates the event on the primary calendar and logs it", async () => {
    await connect();
    replies[`POST ${EVENTS_PATH}`] = { ...standup, id: "new1", summary: "Planning" };

    const res = await create({
      ...event,
      description: "Agenda",
      attendees: ["a@x.example"],
      conferenceLink: true,
    });
    expect(res.status).toBe(201);
    expect((await json(res)).id).toBe("new1");
    const call = seen.at(-1) as Seen;
    expect(call.auth).toBe("Bearer stored-at");
    expect(call.query.get("conferenceDataVersion")).toBe("1");
    const sent = JSON.parse(call.body);
    expect(sent).toMatchObject({
      summary: "Planning",
      start: { dateTime: "2026-05-25T10:00:00Z" },
      end: { dateTime: "2026-05-25T11:00:00Z" },
      description: "Agenda",
      attendees: [{ email: "a@x.example" }],
    });
    expect(typeof sent.conferenceData.createRequest.requestId).toBe("string");
    const [logged] = await sql`SELECT type, source, payload FROM events`;
    expect(logged).toEqual({
      type: "calendar.event_created",
      source: "calendar",
      payload: { eventId: "new1", title: "Planning", start: "2026-05-25T09:00:00Z" },
    });
  });

  it("sends an all-day event as dates", async () => {
    await connect();
    replies[`POST ${EVENTS_PATH}`] = {
      id: "d1",
      start: { date: "2026-05-25" },
      end: { date: "2026-05-26" },
    };
    const res = await create({
      ...event,
      start: "2026-05-25T00:00:00Z",
      end: "2026-05-26",
      allDay: true,
    });
    expect(res.status).toBe(201);
    const call = seen.at(-1) as Seen;
    expect(call.query.has("conferenceDataVersion")).toBe(false);
    const sent = JSON.parse(call.body);
    expect(sent.start).toEqual({ date: "2026-05-25" });
    expect(sent.end).toEqual({ date: "2026-05-26" });
    expect(sent.attendees).toBeUndefined();
    expect(sent.conferenceData).toBeUndefined();
  });

  it("answers 502 when Google refuses", async () => {
    await connect();
    replies[`POST ${EVENTS_PATH}`] = 403;
    const res = await create(event);
    expect(res.status).toBe(502);
    expect(await json(res)).toEqual({ error: "google calendar create -> 403" });
    expect(await sql`SELECT id FROM events`).toHaveLength(0);
  });
});

describe("disconnecting the calendar", () => {
  it("forgets the stored token", async () => {
    await connect();
    const res = await app.request("/api/calendar/disconnect", { method: "POST", headers: auth });
    expect(await json(res)).toEqual({ ok: true });
    expect(await sql`SELECT id FROM google_tokens`).toHaveLength(0);
  });
});

describe("the OAuth callback", () => {
  const callback = (query: string) => app.request(`/oauth/google/callback?${query}`);
  async function issuedState(): Promise<string> {
    const res = await app.request("/api/calendar/auth-url", { headers: auth });
    return new URL((await json(res)).url).searchParams.get("state") as string;
  }

  it("reports a refusal by its code alone", async () => {
    const denied = await callback("error=access_denied");
    expect(denied.status).toBe(400);
    expect(await denied.text()).toContain("Authorization failed (access_denied).");

    const prose = await callback(`error=${encodeURIComponent("<b>visit evil.example</b>")}`);
    const html = await prose.text();
    expect(html).toContain("Authorization failed.");
    expect(html).not.toContain("evil");
  });

  it("refuses a state it didn't issue, or one already used", async () => {
    const bad = await callback("code=c&state=nope");
    expect(bad.status).toBe(400);
    expect(await bad.text()).toContain("Invalid or expired authorization.");
    expect((await callback("code=c")).status).toBe(400);
    expect(seen).toHaveLength(0);
  });

  it("exchanges the code and stores the token, once per state", async () => {
    replies["POST /token"] = {
      access_token: "fresh-at",
      refresh_token: "fresh-rt",
      expires_in: 3600,
      scope: CALENDAR_SCOPE,
    };
    const state = await issuedState();

    const res = await callback(`code=the-code&state=${state}`);
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toContain("text/html");
    expect(await res.text()).toContain("Calendar connected. You can close this tab.");
    const form = new URLSearchParams((seen.at(-1) as Seen).body);
    expect(form.get("grant_type")).toBe("authorization_code");
    expect(form.get("code")).toBe("the-code");
    expect(form.get("redirect_uri")).toBe("http://127.0.0.1:4321/oauth/google/callback");
    const rows = await sql`SELECT access_token, refresh_token, scope FROM google_tokens`;
    expect([...rows]).toEqual([
      { access_token: "fresh-at", refresh_token: "fresh-rt", scope: CALENDAR_SCOPE },
    ]);

    expect((await callback(`code=the-code&state=${state}`)).status).toBe(400);
  });

  it("answers 502 when the exchange fails", async () => {
    replies["POST /token"] = 400;
    const res = await callback(`code=c&state=${await issuedState()}`);
    expect(res.status).toBe(502);
    expect(await res.text()).toContain("Token exchange failed");
    expect(await sql`SELECT id FROM google_tokens`).toHaveLength(0);
  });
});
