import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";

// The route contract server/crates/yarvis-server/tests/app/cc.rs checks
// against the Rust port; the two should agree.

const url = process.env.TEST_DATABASE_URL ?? "postgres://localhost:5432/yarvis_test";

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

const priorHome = process.env.CLAUDE_HOME;
let home = "";
let outside = "";

const get = (path: string) => app.request(`/api/cc${path}`, { headers: auth });

function session(dir: string, id: string, lines: unknown[], mtime?: number) {
  const folder = join(home, "projects", dir);
  mkdirSync(folder, { recursive: true });
  const file = join(folder, `${id}.jsonl`);
  writeFileSync(file, lines.map((l) => (typeof l === "string" ? l : JSON.stringify(l))).join("\n"));
  if (mtime !== undefined) utimesSync(file, mtime, mtime);
}

const userLine = (extra: Record<string, unknown> = {}) => ({
  type: "user",
  sessionId: "s1",
  timestamp: "2026-05-01T10:00:00Z",
  cwd: "/Users/x/proj",
  gitBranch: "main",
  message: { role: "user", content: "first prompt" },
  ...extra,
});

beforeEach(() => {
  home = mkdtempSync(join(tmpdir(), "yarvis-cc-routes-"));
  outside = mkdtempSync(join(tmpdir(), "yarvis-cc-outside-"));
  process.env.CLAUDE_HOME = home;
});

afterEach(() => {
  rmSync(home, { recursive: true, force: true });
  rmSync(outside, { recursive: true, force: true });
  if (priorHome === undefined) delete process.env.CLAUDE_HOME;
  else process.env.CLAUDE_HOME = priorHome;
});

afterAll(() => {
  if (priorHome === undefined) delete process.env.CLAUDE_HOME;
  else process.env.CLAUDE_HOME = priorHome;
});

describe("cc routes", () => {
  it("requires the bearer token", async () => {
    const res = await app.request("/api/cc/projects");
    expect(res.status).toBe(401);
  });

  it("lists nothing when ~/.claude has no projects", async () => {
    const res = await get("/projects");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual([]);
    expect(await (await get("/plans")).json()).toEqual([]);
    expect(await (await get("/history")).json()).toEqual([]);
    expect(await (await get("/projects/nope/sessions")).json()).toEqual([]);
  });

  it("lists projects with their real cwd, newest first, skipping empty ones", async () => {
    session("-Users-x-old", "a", [userLine({ cwd: "/Users/x/old" })], 1_700_000_000);
    session("-Users-x-new", "b", [userLine({ cwd: "/Users/x/new" })], 1_700_100_000);
    session("-Users-x-new", "c", [userLine({ cwd: "/Users/x/newer" })], 1_700_200_000);
    // No cwd recorded: the directory name is decoded instead.
    session("-Users-x-bare", "d", [{ type: "last-prompt", lastPrompt: "p" }], 1_600_000_000);
    mkdirSync(join(home, "projects", "empty"), { recursive: true });
    writeFileSync(join(home, "projects", "stray.txt"), "x");
    session("notes", "ignored", [userLine()]);
    rmSync(join(home, "projects", "notes", "ignored.jsonl"));
    writeFileSync(join(home, "projects", "notes", "readme.md"), "x");

    const body = await (await get("/projects")).json();
    expect(body).toEqual([
      {
        dir: "-Users-x-new",
        path: "/Users/x/newer",
        sessionCount: 2,
        updatedAt: "2023-11-17T05:46:40.000Z",
      },
      {
        dir: "-Users-x-old",
        path: "/Users/x/old",
        sessionCount: 1,
        updatedAt: "2023-11-14T22:13:20.000Z",
      },
      {
        dir: "-Users-x-bare",
        path: "/Users/x/bare",
        sessionCount: 1,
        updatedAt: "2020-09-13T12:26:40.000Z",
      },
    ]);
  });

  it("summarizes a project's sessions, newest first", async () => {
    session("p", "s1", [
      { type: "custom-title", customTitle: "My Session", sessionId: "s1" },
      userLine(),
      {
        type: "assistant",
        sessionId: "s1",
        timestamp: "2026-05-01T10:01:00Z",
        message: { role: "assistant", content: [{ type: "text", text: "hello" }] },
      },
      { type: "last-prompt", lastPrompt: "final prompt", sessionId: "s1" },
      "definitely not json{",
    ]);
    // No sessionId on any line: the file name stands in.
    session("p", "nameless", [
      { type: "user", timestamp: "2026-06-01T00:00:00Z", message: { role: "user", content: "x" } },
    ]);
    session("p", "empty", []);
    writeFileSync(join(home, "projects", "p", "notes.txt"), "not a session");

    const res = await get("/projects/p/sessions");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual([
      {
        id: "nameless",
        title: null,
        firstPrompt: "x",
        lastPrompt: null,
        messageCount: 1,
        cwd: null,
        gitBranch: null,
        startedAt: "2026-06-01T00:00:00Z",
        updatedAt: "2026-06-01T00:00:00Z",
      },
      {
        id: "s1",
        title: "My Session",
        firstPrompt: "first prompt",
        lastPrompt: "final prompt",
        messageCount: 2,
        cwd: "/Users/x/proj",
        gitBranch: "main",
        startedAt: "2026-05-01T10:00:00Z",
        updatedAt: "2026-05-01T10:01:00Z",
      },
      {
        id: "empty",
        title: null,
        firstPrompt: null,
        lastPrompt: null,
        messageCount: 0,
        cwd: null,
        gitBranch: null,
        startedAt: null,
        updatedAt: null,
      },
    ]);
  });

  it("returns a session's transcript", async () => {
    session("p", "s1", [
      userLine(),
      {
        type: "assistant",
        timestamp: "2026-05-01T10:01:00Z",
        message: {
          role: "assistant",
          content: [
            { type: "text", text: "hello" },
            { type: "tool_use", name: "Bash" },
          ],
        },
      },
      { type: "assistant", message: { role: "assistant", content: [{ type: "tool_use" }] } },
      { type: "assistant", message: { content: [] } },
      { type: "user", message: { content: "no timestamp, no role" } },
      { type: "last-prompt", lastPrompt: "skipped" },
    ]);
    const res = await get("/projects/p/sessions/s1");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual([
      { role: "user", text: "first prompt", timestamp: "2026-05-01T10:00:00Z" },
      { role: "assistant", text: "hello\n[tool: Bash]", timestamp: "2026-05-01T10:01:00Z" },
      { role: "assistant", text: "[tool: ?]", timestamp: null },
      { role: "user", text: "no timestamp, no role", timestamp: null },
    ]);
  });

  it("answers 400 for a transcript that doesn't exist", async () => {
    const res = await get("/projects/p/sessions/missing");
    expect(res.status).toBe(400);
    expect(await res.json()).toEqual({ error: "invalid session" });
  });

  // The Rust port answers 404 (from native_guard, which also guards the proxy)
  // where this answers 400 for a dot segment or an encoded separator in a name.
  // Both refuse; the Rust suite checks its own status for those names.
  it("refuses project and session names that could leave the directory", async () => {
    writeFileSync(join(outside, "secret.jsonl"), JSON.stringify(userLine()));
    writeFileSync(join(home, "secret.jsonl"), JSON.stringify(userLine()));
    session("p", "s1", [userLine()]);
    // A bare ".." never reaches the route: the URL parser resolves it first.
    for (const dir of ["...", "a%2Fb", "a%5Cb", "..%2Foutside", "a%00b", "a%20b", "%C3%A9"]) {
      const res = await get(`/projects/${dir}/sessions`);
      expect(res.status, dir).toBe(400);
      expect(await res.json()).toEqual({ error: "invalid project" });
    }
    for (const id of ["...", "..%2Fsecret", "%2E%2E%2Fsecret", "p%2F..%2F..%2Fsecret", "a%00b"]) {
      const res = await get(`/projects/p/sessions/${id}`);
      expect(res.status, id).toBe(400);
      expect(await res.json()).toEqual({ error: "invalid session" });
    }
    const dir = await get("/projects/..%2Fsecret/sessions/s1");
    expect(dir.status).toBe(400);
  });

  it("takes empty timestamps as unset when a later line has one", async () => {
    session("p", "ts", [
      { type: "user", timestamp: "", message: { role: "user", content: "x" } },
      { type: "user", timestamp: "2026-05-01T10:00:00Z", message: { role: "user", content: "y" } },
      { type: "user", timestamp: "2026-05-01T09:00:00Z", message: { role: "user", content: "z" } },
    ]);
    session("p", "only-empty", [{ type: "user", timestamp: "" }]);
    const body = (await (await get("/projects/p/sessions")).json()) as any[];
    const byId = Object.fromEntries(body.map((s) => [s.id, s]));
    expect(byId.ts.startedAt).toBe("2026-05-01T09:00:00Z");
    expect(byId.ts.updatedAt).toBe("2026-05-01T10:00:00Z");
    expect(byId["only-empty"].startedAt).toBe("");
  });

  it("accepts a session id ending in a dot", async () => {
    mkdirSync(join(home, "projects", "p"), { recursive: true });
    writeFileSync(join(home, "projects", "p", "a..jsonl"), JSON.stringify(userLine()));
    const res = await get("/projects/p/sessions/a.");
    expect(res.status).toBe(200);
    expect(((await res.json()) as any[]).length).toBe(1);
  });

  it("skips a directory named like a session and refuses it as a transcript", async () => {
    session("p", "ok", [userLine()]);
    mkdirSync(join(home, "projects", "p", "trap.jsonl"));
    const list = (await (await get("/projects/p/sessions")).json()) as any[];
    expect(list.length).toBe(1);
    expect((await get("/projects/p/sessions/trap")).status).toBe(400);
  });

  it("refuses a directory named like a plan", async () => {
    mkdirSync(join(home, "plans", "x.md"), { recursive: true });
    const res = await get("/plans/x.md");
    expect(res.status).toBe(400);
    expect(await res.json()).toEqual({ error: "invalid plan" });
  });

  // Symlinks are followed, not refused: ~/.claude is the user's own. The Rust
  // port pins the same in tests/app/cc.rs.
  it("follows a symlinked session file and plan", async () => {
    writeFileSync(join(outside, "real.jsonl"), JSON.stringify(userLine()));
    writeFileSync(join(outside, "real.md"), "# Linked\n");
    mkdirSync(join(home, "projects", "p"), { recursive: true });
    mkdirSync(join(home, "plans"), { recursive: true });
    symlinkSync(join(outside, "real.jsonl"), join(home, "projects", "p", "link.jsonl"));
    symlinkSync(join(outside, "real.md"), join(home, "plans", "link.md"));
    const transcript = await get("/projects/p/sessions/link");
    expect(transcript.status).toBe(200);
    expect(((await transcript.json()) as any[])[0].text).toBe("first prompt");
    expect(await (await get("/plans/link.md")).json()).toEqual({
      name: "link.md",
      content: "# Linked\n",
    });
  });

  it("lists plans with their titles, newest first", async () => {
    const plans = join(home, "plans");
    mkdirSync(plans, { recursive: true });
    writeFileSync(join(plans, "old.md"), "intro\n# The Plan\nbody");
    writeFileSync(join(plans, "new.md"), "no heading");
    writeFileSync(join(plans, "crlf.md"), "# Windows\r\nbody");
    writeFileSync(join(plans, "sub.txt"), "ignored");
    utimesSync(join(plans, "old.md"), 1_700_000_000, 1_700_000_000);
    utimesSync(join(plans, "new.md"), 1_700_100_000, 1_700_100_000);
    utimesSync(join(plans, "crlf.md"), 1_700_050_000, 1_700_050_000);

    const res = await get("/plans");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual([
      { name: "new.md", title: null, updatedAt: "2023-11-16T02:00:00.000Z", size: 10 },
      { name: "crlf.md", title: null, updatedAt: "2023-11-15T12:06:40.000Z", size: 15 },
      { name: "old.md", title: "The Plan", updatedAt: "2023-11-14T22:13:20.000Z", size: 21 },
    ]);
  });

  it("returns a plan's content", async () => {
    mkdirSync(join(home, "plans"), { recursive: true });
    writeFileSync(join(home, "plans", "a.md"), "# A\nbody\n");
    const res = await get("/plans/a.md");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ name: "a.md", content: "# A\nbody\n" });
  });

  it("refuses plan names that aren't plain markdown files", async () => {
    mkdirSync(join(home, "plans"), { recursive: true });
    writeFileSync(join(home, "plans", "a.txt"), "x");
    writeFileSync(join(home, "secret.md"), "x");
    for (const name of [
      "a.txt",
      "missing.md",
      "..%2Fsecret.md",
      "...",
      "a%2Fb.md",
      "a%00.md",
      "a.md%20",
    ]) {
      const res = await get(`/plans/${name}`);
      expect(res.status, name).toBe(400);
      expect(await res.json()).toEqual({ error: "invalid plan" });
    }
  });

  describe("history", () => {
    const entry = (display: string, project: string | null, timestamp: number | null) => ({
      display,
      project,
      timestamp,
    });

    beforeEach(() => {
      writeFileSync(
        join(home, "history.jsonl"),
        [
          JSON.stringify({ display: "one", project: "/a", timestamp: 1 }),
          "garbage",
          JSON.stringify({ display: "two", project: "/b", timestamp: 2 }),
          JSON.stringify({ display: "three", project: "/a", timestamp: 3 }),
          JSON.stringify({ display: 4, project: 5, timestamp: "6" }),
          "",
        ].join("\n"),
      );
    });

    it("returns entries newest first, 50 at most by default", async () => {
      const res = await get("/history");
      expect(res.status).toBe(200);
      expect(await res.json()).toEqual([
        entry("", null, null),
        entry("three", "/a", 3),
        entry("two", "/b", 2),
        entry("one", "/a", 1),
      ]);
    });

    it("limits, filters by project, and falls back on an unreadable limit", async () => {
      expect(
        ((await (await get("/history?limit=2")).json()) as any[]).map((e: any) => e.display),
      ).toEqual(["", "three"]);
      expect(((await (await get("/history?limit=0")).json()) as any[]).length).toBe(0);
      expect(((await (await get("/history?limit=abc")).json()) as any[]).length).toBe(4);
      expect(((await (await get("/history?limit=1.9")).json()) as any[]).length).toBe(1);
      // A negative limit is `slice(0, -1)`: it drops the oldest entry.
      expect(
        ((await (await get("/history?limit=-1")).json()) as any[]).map((e: any) => e.display),
      ).toEqual(["", "three", "two"]);
      expect(
        ((await (await get("/history?project=%2Fa")).json()) as any[]).map((e: any) => e.display),
      ).toEqual(["three", "one"]);
      expect(
        ((await (await get("/history?project=%2Fa&limit=1")).json()) as any[]).map(
          (e: any) => e.display,
        ),
      ).toEqual(["three"]);
      expect(((await (await get("/history?project=")).json()) as any[]).length).toBe(4);
      expect(await (await get("/history?project=%2Fnone")).json()).toEqual([]);
    });
  });
});
