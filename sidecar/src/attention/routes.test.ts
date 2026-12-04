import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createHmac } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import postgres from "postgres";
import { createApp } from "../app.ts";
import type { Config } from "../config.ts";
import { resetPendingPermissions } from "./permissions.ts";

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

/** The token the core puts in a PTY's environment (`session_token` in pty.rs). */
const tokenFor = (sessionKey: string) =>
  createHmac("sha256", config.token).update(`session:${sessionKey}`).digest("hex");

const bearer = { Authorization: "Bearer test-token", "Content-Type": "application/json" };
const ingestAuth = {
  Authorization: "Bearer test-attention-token",
  "Content-Type": "application/json",
};

/** A workspace row the FK on attention_items.workspace_id can reference. */
async function seedWorkspace(id: string, name: string) {
  await sql`INSERT INTO workspaces (id, name, slug, status, root_path)
            VALUES (${id}, ${name}, ${name}, 'active', '/tmp/ws')`;
}

beforeEach(async () => {
  await sql`TRUNCATE attention_items, workspaces RESTART IDENTITY CASCADE`;
});

afterAll(async () => {
  await sql.end();
});

const workspaceId = "11111111-1111-1111-1111-111111111111";

describe("attention ingest route", () => {
  it("creates an item with the scoped attention token and titles it from the workspace", async () => {
    await seedWorkspace(workspaceId, "Fix the API");
    const res = await app.request("/ingest/attention", {
      method: "POST",
      headers: ingestAuth,
      body: JSON.stringify({
        workspaceId,
        sessionKey: `ws-claude:${workspaceId}`,
        kind: "permission",
      }),
    });
    expect(res.status).toBe(201);

    const list = await app.request("/api/attention?status=pending", { headers: bearer });
    const rows = (await list.json()) as { title: string; kind: string }[];
    expect(rows).toHaveLength(1);
    expect(rows[0]!.title).toBe("Fix the API");
    expect(rows[0]!.kind).toBe("permission");
  });

  it("files a session's item under its workspace's work stream, else build", async () => {
    await sql`TRUNCATE work_streams CASCADE`;
    await seedWorkspace(workspaceId, "Review Sam's PR");
    const ingest = (sessionKey: string) =>
      app.request("/ingest/attention", {
        method: "POST",
        headers: ingestAuth,
        body: JSON.stringify({ workspaceId, sessionKey, kind: "idle" }),
      });

    await ingest(`ws-claude:${workspaceId}`);
    const [stream] = await sql<{ id: string }[]>`
      INSERT INTO work_streams (title, category) VALUES ('Review', 'review') RETURNING id`;
    await sql`INSERT INTO work_stream_links (stream_id, kind, ref_key, ref)
              VALUES (${stream!.id}, 'workspace', ${JSON.stringify(["workspace", workspaceId])},
                      ${sql.json({ kind: "workspace", workspaceId })})`;
    await ingest(`ws:${workspaceId}/t2/p1`);

    const list = await app.request("/api/attention?status=pending", { headers: bearer });
    const rows = (await list.json()) as { sessionKey: string; category: string }[];
    expect(Object.fromEntries(rows.map((r) => [r.sessionKey, r.category]))).toEqual({
      [`ws-claude:${workspaceId}`]: "build",
      [`ws:${workspaceId}/t2/p1`]: "review",
    });
  });

  it("rejects the ingest endpoint without the attention token", async () => {
    const noAuth = await app.request("/ingest/attention", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ workspaceId, sessionKey: "ws-claude:x", kind: "idle" }),
    });
    expect(noAuth.status).toBe(401);

    // The full-access bearer must NOT be accepted here — the point of the scope.
    const wrongToken = await app.request("/ingest/attention", {
      method: "POST",
      headers: bearer,
      body: JSON.stringify({ workspaceId, sessionKey: "ws-claude:x", kind: "idle" }),
    });
    expect(wrongToken.status).toBe(401);
  });

  it("requires the main bearer to read the stream list", async () => {
    const res = await app.request("/api/attention");
    expect(res.status).toBe(401);
  });

  it("never lets the ingest token reach the read/mutate routes", async () => {
    // The token now rides in every navigable PTY, so "create-only" is the whole
    // reason that is safe — pin it from the other direction too.
    const attentionOnly = { Authorization: "Bearer test-attention-token" };
    expect((await app.request("/api/attention", { headers: attentionOnly })).status).toBe(401);

    const cleared = await app.request("/api/attention/clear", {
      method: "POST",
      headers: { ...attentionOnly, "Content-Type": "application/json" },
      body: JSON.stringify({ workspaceId, status: "read" }),
    });
    expect(cleared.status).toBe(401);

    const patched = await app.request(`/api/attention/${workspaceId}`, {
      method: "PATCH",
      headers: { ...attentionOnly, "Content-Type": "application/json" },
      body: JSON.stringify({ status: "read" }),
    });
    expect(patched.status).toBe(401);
  });

  it("rejects a workspace id that isn't a uuid rather than failing at the database", async () => {
    const res = await app.request("/ingest/attention", {
      method: "POST",
      headers: ingestAuth,
      body: JSON.stringify({ workspaceId: "not-a-uuid", sessionKey: "ws:x/t1/p1", kind: "idle" }),
    });
    expect(res.status).toBe(400);
  });

  it("points an item at the terminal session that raised it", async () => {
    await seedWorkspace(workspaceId, "Fix the API");
    const sessionKey = `ws:${workspaceId}/t2/p1`;
    await app.request("/ingest/attention", {
      method: "POST",
      headers: ingestAuth,
      body: JSON.stringify({ workspaceId, sessionKey, kind: "permission" }),
    });

    const list = await app.request("/api/attention?status=pending", { headers: bearer });
    const rows = (await list.json()) as { sessionKey: string; navTarget: unknown }[];
    expect(rows[0]!.sessionKey).toBe(sessionKey);
    expect(rows[0]!.navTarget).toEqual({ type: "terminal", sessionKey, workspaceId });
  });

  it("accepts a session outside any workspace", async () => {
    const res = await app.request("/ingest/attention", {
      method: "POST",
      headers: ingestAuth,
      body: JSON.stringify({ sessionKey: "tab:terminal/t1/p1", kind: "idle" }),
    });
    expect(res.status).toBe(201);

    const list = await app.request("/api/attention?status=pending", { headers: bearer });
    const rows = (await list.json()) as { workspaceId: string | null; navTarget: unknown }[];
    expect(rows[0]!.workspaceId).toBeNull();
    expect(rows[0]!.navTarget).toEqual({ type: "terminal", sessionKey: "tab:terminal/t1/p1" });
  });

  it("clears a whole workspace's pending items in one request", async () => {
    await seedWorkspace(workspaceId, "WS");
    for (const sessionKey of [`ws-claude:${workspaceId}`, `ws:${workspaceId}/t2/p1`]) {
      await app.request("/ingest/attention", {
        method: "POST",
        headers: ingestAuth,
        body: JSON.stringify({ workspaceId, sessionKey, kind: "idle" }),
      });
    }

    const cleared = await app.request("/api/attention/clear", {
      method: "POST",
      headers: bearer,
      body: JSON.stringify({ workspaceId, status: "read" }),
    });
    expect(cleared.status).toBe(200);
    expect((await cleared.json()) as unknown[]).toHaveLength(2);

    const after = await app.request("/api/attention?status=pending", { headers: bearer });
    expect((await after.json()) as unknown[]).toHaveLength(0);
  });

  it("rejects a clear that names no scope, or both at once", async () => {
    const none = await app.request("/api/attention/clear", {
      method: "POST",
      headers: bearer,
      body: JSON.stringify({ status: "read" }),
    });
    expect(none.status).toBe(400);

    // Both would clear the union, not the intersection the body appears to name.
    const both = await app.request("/api/attention/clear", {
      method: "POST",
      headers: bearer,
      body: JSON.stringify({ workspaceId, sessionKey: "ws-claude:x", status: "read" }),
    });
    expect(both.status).toBe(400);
  });

  it("patches an item's status", async () => {
    await seedWorkspace(workspaceId, "WS");
    await app.request("/ingest/attention", {
      method: "POST",
      headers: ingestAuth,
      body: JSON.stringify({ workspaceId, sessionKey: `ws-claude:${workspaceId}`, kind: "idle" }),
    });
    const list = await app.request("/api/attention?status=pending", { headers: bearer });
    const [row] = (await list.json()) as { id: string }[];

    const patched = await app.request(`/api/attention/${row!.id}`, {
      method: "PATCH",
      headers: bearer,
      body: JSON.stringify({ status: "read" }),
    });
    expect(patched.status).toBe(200);

    const after = await app.request("/api/attention?status=pending", { headers: bearer });
    expect((await after.json()) as unknown[]).toHaveLength(0);
  });
});

describe("permission requests", () => {
  const sessionKey = `ws:${workspaceId}/t1/p1`;
  const permissionAuth = {
    ...ingestAuth,
    "X-Yarvis-Workspace-Id": workspaceId,
    "X-Yarvis-Session-Key": sessionKey,
    "X-Yarvis-Session-Token": tokenFor(sessionKey),
  };
  const hookInput = {
    session_id: "s1",
    cwd: "/nonexistent/for/test",
    tool_name: "Bash",
    tool_input: { command: "rm -rf build", description: "Clean the build output" },
  };

  afterEach(() => resetPendingPermissions());

  async function waitingRequests() {
    const res = await app.request(`/api/attention/permissions?sessionKey=${sessionKey}`, {
      headers: bearer,
    });
    return (await res.json()) as {
      id: string;
      lastReply: string | null;
      lastPrompt: string | null;
    }[];
  }

  /**
   * Starts a hook's request, then waits until the app can see it. Returns the
   * newest request's id, so calling it twice gives two different ones.
   */
  async function ask(
    input: unknown = hookInput,
    signal?: AbortSignal,
  ): Promise<{ response: Promise<Response>; id: string }> {
    const before = (await waitingRequests()).length;
    const response = Promise.resolve(
      app.request(
        new Request("http://localhost/ingest/permission", {
          method: "POST",
          headers: permissionAuth,
          body: JSON.stringify(input),
          signal,
        }),
      ),
    );
    for (let i = 0; i < 300; i++) {
      const waiting = await waitingRequests();
      if (waiting.length > before) return { response, id: waiting.at(-1)!.id };
      await Bun.sleep(10);
    }
    throw new Error("the request never became visible");
  }

  /** The item is raised beside the request rather than before it. */
  async function untilItemRaised() {
    for (let i = 0; i < 300 && (await pendingItems()).length === 0; i++) await Bun.sleep(10);
  }

  async function decide(id: string, decision: unknown) {
    return app.request(`/api/attention/permissions/${id}`, {
      method: "POST",
      headers: bearer,
      body: JSON.stringify(decision),
    });
  }

  async function pendingItems() {
    const list = await app.request("/api/attention?status=pending", { headers: bearer });
    return (await list.json()) as { kind: string; body: string; title: string }[];
  }

  it("shows what is being asked, and answers the hook with an approval", async () => {
    await seedWorkspace(workspaceId, "Fix the API");
    const { response, id } = await ask();

    const [waiting] = (await (
      await app.request("/api/attention/permissions", { headers: bearer })
    ).json()) as { toolName: string; toolInput: unknown; workspaceName: string }[];
    expect(waiting!.toolName).toBe("Bash");
    expect(waiting!.toolInput).toEqual(hookInput.tool_input);
    expect(waiting!.workspaceName).toBe("Fix the API");

    await untilItemRaised();
    const [item] = await pendingItems();
    expect(item).toMatchObject({ kind: "permission", title: "Fix the API" });
    expect(item!.body).toBe("Bash: rm -rf build");

    expect((await decide(id, { behavior: "allow" })).status).toBe(200);
    const hookReply = await response;
    expect(await hookReply.json()).toEqual({
      hookSpecificOutput: { hookEventName: "PermissionRequest", decision: { behavior: "allow" } },
    });
    expect(await pendingItems()).toHaveLength(0);
  });

  it("passes a denial's message on to Claude", async () => {
    await seedWorkspace(workspaceId, "WS");
    const { response, id } = await ask();
    await decide(id, { behavior: "deny", message: "Use the clean script instead" });
    expect(await (await response).json()).toEqual({
      hookSpecificOutput: {
        hookEventName: "PermissionRequest",
        decision: { behavior: "deny", message: "Use the clean script instead" },
      },
    });
  });

  describe("AskUserQuestion", () => {
    const questionInput = {
      ...hookInput,
      tool_name: "AskUserQuestion",
      tool_input: {
        questions: [
          {
            question: "Which database?",
            header: "Database",
            options: [{ label: "Postgres" }, { label: "SQLite" }],
            multiSelect: false,
          },
          { question: "Anything else?", options: [{ label: "No" }, { label: "Yes" }] },
        ],
      },
    };
    const answers = { "Which database?": "Postgres", "Anything else?": "Keep it local" };

    it("shows the first question as the item's summary", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask(questionInput);
      await untilItemRaised();
      const [item] = await pendingItems();
      expect(item!.body).toBe("AskUserQuestion: Which database?");
    });

    it("answers the hook with the questions and the user's answers", async () => {
      await seedWorkspace(workspaceId, "WS");
      const { response, id } = await ask(questionInput);
      expect((await decide(id, { behavior: "answer", answers })).status).toBe(200);
      expect(await (await response).json()).toEqual({
        hookSpecificOutput: {
          hookEventName: "PermissionRequest",
          decision: {
            behavior: "allow",
            updatedInput: { ...questionInput.tool_input, answers },
          },
        },
      });
      expect(await pendingItems()).toHaveLength(0);
    });

    it("clears the idle item Claude Code raised while the question waited", async () => {
      await seedWorkspace(workspaceId, "WS");
      const { response, id } = await ask(questionInput);
      await untilItemRaised();
      await app.request("/ingest/attention", {
        method: "POST",
        headers: ingestAuth,
        body: JSON.stringify({ workspaceId, sessionKey, kind: "idle" }),
      });
      expect((await pendingItems()).map((i) => i.kind).sort()).toEqual(["idle", "permission"]);

      await decide(id, { behavior: "answer", answers });
      await response;
      expect(await pendingItems()).toHaveLength(0);
    });

    it("answers a question longer than a typical one", async () => {
      await seedWorkspace(workspaceId, "WS");
      const question = `Does this plan look right?\n${"- a step\n".repeat(200)}`;
      const longInput = {
        ...questionInput,
        tool_input: { questions: [{ question, options: [{ label: "Yes" }, { label: "No" }] }] },
      };
      const { response, id } = await ask(longInput);
      const res = await decide(id, { behavior: "answer", answers: { [question]: "Yes" } });
      expect(res.status).toBe(200);
      const reply = (await (await response).json()) as {
        hookSpecificOutput: { decision: { updatedInput: { answers: Record<string, string> } } };
      };
      expect(reply.hookSpecificOutput.decision.updatedInput.answers).toEqual({ [question]: "Yes" });
    });

    it("refuses answers that don't cover exactly the prompt's questions", async () => {
      await seedWorkspace(workspaceId, "WS");
      const { id } = await ask(questionInput);
      const missing = { "Which database?": "Postgres" };
      const extra = { ...answers, "Something else?": "x" };
      expect((await decide(id, { behavior: "answer", answers: missing })).status).toBe(400);
      expect((await decide(id, { behavior: "answer", answers: extra })).status).toBe(400);
      expect(await waitingRequests()).toHaveLength(1);
    });

    it("refuses answers for a prompt that isn't a question", async () => {
      await seedWorkspace(workspaceId, "WS");
      const { id } = await ask();
      const res = await decide(id, { behavior: "answer", answers: { "rm -rf build": "yes" } });
      expect(res.status).toBe(400);
    });

    it("reports an answer to a prompt that's gone", async () => {
      const res = await decide(crypto.randomUUID(), { behavior: "answer", answers });
      expect(res.status).toBe(410);
    });
  });

  describe("settled in the terminal", () => {
    async function settle(body: unknown, headers: Record<string, string> = permissionAuth) {
      return app.request("/ingest/permission/settled", {
        method: "POST",
        headers,
        body: JSON.stringify(body),
      });
    }

    it("drops the request for a call that ran, and clears its item", async () => {
      await seedWorkspace(workspaceId, "WS");
      const { response } = await ask();
      await untilItemRaised();
      const res = await settle({
        hook_event_name: "PostToolUse",
        tool_name: "Bash",
        tool_input: hookInput.tool_input,
      });
      expect(res.status).toBe(204);
      expect((await response).status).toBe(204);
      expect(await waitingRequests()).toHaveLength(0);
      expect(await pendingItems()).toHaveLength(0);
    });

    it("keeps a request whose call hasn't run", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask();
      await settle({
        hook_event_name: "PostToolUse",
        tool_name: "Bash",
        tool_input: { command: "bun test" },
      });
      expect(await waitingRequests()).toHaveLength(1);
    });

    it("matches a question that ran with its answers added", async () => {
      await seedWorkspace(workspaceId, "WS");
      const tool_input = { questions: [{ question: "Which?", options: [{ label: "A" }] }] };
      await ask({ ...hookInput, tool_name: "AskUserQuestion", tool_input });
      await settle({
        hook_event_name: "PostToolUse",
        tool_name: "AskUserQuestion",
        tool_input: { ...tool_input, answers: { "Which?": "A" } },
      });
      expect(await waitingRequests()).toHaveLength(0);
    });

    it("drops only the older of two identical requests for one call", async () => {
      await seedWorkspace(workspaceId, "WS");
      const first = await ask();
      const second = await ask();
      await settle({
        hook_event_name: "PostToolUse",
        tool_name: "Bash",
        tool_input: hookInput.tool_input,
      });
      expect((await first.response).status).toBe(204);
      expect((await waitingRequests()).map((r) => r.id)).toEqual([second.id]);
    });

    it("leaves a request for another tool with the same input", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask();
      await settle({
        hook_event_name: "PostToolUse",
        tool_name: "Shell",
        tool_input: hookInput.tool_input,
      });
      expect(await waitingRequests()).toHaveLength(1);
    });

    it("ignores events that say nothing about a prompt", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask();
      expect((await settle({ hook_event_name: "PostToolUse" })).status).toBe(204);
      expect((await settle({ hook_event_name: "Notification" })).status).toBe(204);
      expect(await waitingRequests()).toHaveLength(1);
    });

    for (const event of ["Stop", "UserPromptSubmit"]) {
      it(`drops every request from the session on ${event}`, async () => {
        await seedWorkspace(workspaceId, "WS");
        const first = await ask();
        const second = await ask({ ...hookInput, tool_input: { command: "bun test" } });
        await untilItemRaised();
        await settle({ hook_event_name: event });
        expect((await first.response).status).toBe(204);
        expect((await second.response).status).toBe(204);
        expect(await waitingRequests()).toHaveLength(0);
        expect(await pendingItems()).toHaveLength(0);
      });
    }

    it("leaves another terminal's prompts alone", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask();
      const other = `ws:${workspaceId}/t9/p1`;
      await settle(
        { hook_event_name: "Stop" },
        {
          ...permissionAuth,
          "X-Yarvis-Session-Key": other,
          "X-Yarvis-Session-Token": tokenFor(other),
        },
      );
      expect(await waitingRequests()).toHaveLength(1);
    });

    it("refuses a terminal settling another terminal's prompts", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask();
      const res = await settle(
        { hook_event_name: "Stop" },
        { ...permissionAuth, "X-Yarvis-Session-Token": "forged" },
      );
      expect(res.status).toBe(403);
      expect(await waitingRequests()).toHaveLength(1);
    });
  });

  it("leaves a session's prompts to its terminal once it holds too many", async () => {
    await seedWorkspace(workspaceId, "WS");
    for (let i = 0; i < 8; i++) await ask();
    const ninth = await app.request("/ingest/permission", {
      method: "POST",
      headers: permissionAuth,
      body: JSON.stringify(hookInput),
    });
    expect(ninth.status).toBe(204);
    expect(await waitingRequests()).toHaveLength(8);
  });

  it("hands the prompt back to the terminal with an empty reply and keeps the item", async () => {
    await seedWorkspace(workspaceId, "WS");
    const { response, id } = await ask();
    await decide(id, { behavior: "terminal" });
    const reply = await response;
    expect(reply.status).toBe(204);
    expect(await reply.text()).toBe("");
    expect(await pendingItems()).toHaveLength(1);
  });

  it("drops the request and resolves the item when the hook goes away", async () => {
    // What happens when the prompt is answered in the terminal: Claude Code
    // kills the hook, which closes its connection.
    await seedWorkspace(workspaceId, "WS");
    const controller = new AbortController();
    const { response } = await ask(hookInput, controller.signal);
    await untilItemRaised();
    controller.abort();
    await response.catch(() => undefined);
    for (let i = 0; i < 300 && (await pendingItems()).length > 0; i++) await Bun.sleep(10);
    expect(await waitingRequests()).toHaveLength(0);
    expect(await pendingItems()).toHaveLength(0);
  });

  it("keeps the item until every request from the session is answered", async () => {
    await seedWorkspace(workspaceId, "WS");
    const first = await ask();
    const second = await ask({ ...hookInput, tool_input: { command: "bun test" } });
    await untilItemRaised();

    await decide(first.id, { behavior: "allow" });
    await first.response;
    expect(await pendingItems()).toHaveLength(1);
    expect((await waitingRequests()).map((r) => r.id)).toEqual([second.id]);

    await decide(second.id, { behavior: "allow" });
    await second.response;
    expect(await pendingItems()).toHaveLength(0);
  });

  // Every terminal holds the ingest token; the session token is what ties a
  // request to the terminal it claims to come from.
  const badTokens: [string, string | null][] = [
    ["minted for another terminal", tokenFor(`ws:${workspaceId}/t9/p1`)],
    [
      "signed with the ingest token, which every terminal holds",
      createHmac("sha256", config.attentionToken).update(`session:${sessionKey}`).digest("hex"),
    ],
    ["that isn't a token at all", "not-hex"],
    ["that is missing", null],
  ];
  for (const [label, token] of badTokens) {
    it(`refuses a prompt whose session token is ${label}`, async () => {
      const { "X-Yarvis-Session-Token": _, ...rest } = permissionAuth;
      const res = await app.request("/ingest/permission", {
        method: "POST",
        headers: token === null ? rest : { ...rest, "X-Yarvis-Session-Token": token },
        body: JSON.stringify(hookInput),
      });
      expect(res.status).toBe(403);
      expect(await waitingRequests()).toHaveLength(0);
    });
  }

  describe("the session's idle item", () => {
    const raiseIdle = (key: string) =>
      app.request("/ingest/attention", {
        method: "POST",
        headers: ingestAuth,
        body: JSON.stringify({ workspaceId, sessionKey: key, kind: "idle" }),
      });
    const pendingKinds = async () => (await pendingItems()).map((i) => i.kind).sort();

    it("stays while another prompt from the session still waits", async () => {
      await seedWorkspace(workspaceId, "WS");
      const first = await ask();
      const second = await ask({ ...hookInput, tool_input: { command: "bun test" } });
      await untilItemRaised();
      await raiseIdle(sessionKey);

      await decide(first.id, { behavior: "allow" });
      await first.response;
      expect(await pendingKinds()).toEqual(["idle", "permission"]);

      await decide(second.id, { behavior: "allow" });
      await second.response;
      expect(await pendingKinds()).toEqual([]);
    });

    it("stays when the prompt is handed back to the terminal", async () => {
      await seedWorkspace(workspaceId, "WS");
      const { response, id } = await ask();
      await untilItemRaised();
      await raiseIdle(sessionKey);
      await decide(id, { behavior: "terminal" });
      await response;
      expect(await pendingKinds()).toEqual(["idle", "permission"]);
    });

    it("leaves another session's idle item alone", async () => {
      await seedWorkspace(workspaceId, "WS");
      const { response, id } = await ask();
      await untilItemRaised();
      await raiseIdle(`ws:${workspaceId}/t2/p1`);
      await decide(id, { behavior: "allow" });
      await response;
      expect(await pendingKinds()).toEqual(["idle"]);
    });
  });

  it("refuses a decision for a request that is no longer waiting", async () => {
    const res = await decide("00000000-0000-0000-0000-000000000000", { behavior: "allow" });
    expect(res.status).toBe(410);
  });

  it("needs the scoped token to ask and the main bearer to answer", async () => {
    const asked = await app.request("/ingest/permission", {
      method: "POST",
      headers: { ...permissionAuth, Authorization: "Bearer test-token" },
      body: JSON.stringify(hookInput),
    });
    expect(asked.status).toBe(401);

    // A session holding the attention token must not be able to approve itself.
    const answered = await app.request("/api/attention/permissions/x", {
      method: "POST",
      headers: ingestAuth,
      body: JSON.stringify({ behavior: "allow" }),
    });
    expect(answered.status).toBe(401);
  });

  describe("context from the session's transcript", () => {
    const priorHome = process.env.CLAUDE_HOME;
    const cwd = "/Users/me/ws/fix-the-api";
    let home = "";

    beforeEach(() => {
      home = mkdtempSync(join(tmpdir(), "yarvis-cc-home-"));
      process.env.CLAUDE_HOME = home;
      const dir = join(home, "projects", cwd.replace(/[^A-Za-z0-9]/g, "-"));
      mkdirSync(dir, { recursive: true });
      const lines = [
        { type: "user", message: { role: "user", content: "rebuild the client" } },
        {
          type: "assistant",
          message: {
            role: "assistant",
            content: [{ type: "text", text: "Clearing build first." }],
          },
        },
      ];
      writeFileSync(join(dir, "s1.jsonl"), lines.map((l) => JSON.stringify(l)).join("\n"));
    });

    afterEach(() => {
      rmSync(home, { recursive: true, force: true });
      if (priorHome === undefined) delete process.env.CLAUDE_HOME;
      else process.env.CLAUDE_HOME = priorHome;
    });

    it("shows what Claude said before asking and the user's last prompt", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask({ ...hookInput, cwd, session_id: "s1" });
      const [waiting] = await waitingRequests();
      expect(waiting!.lastReply).toBe("Clearing build first.");
      expect(waiting!.lastPrompt).toBe("rebuild the client");
    });

    it("reads nothing for a session id that tries to leave the transcripts folder", async () => {
      await seedWorkspace(workspaceId, "WS");
      await ask({ ...hookInput, cwd, session_id: "../../../../etc/passwd" });
      const [waiting] = await waitingRequests();
      expect(waiting!.lastReply).toBeNull();
      expect(waiting!.lastPrompt).toBeNull();
    });
  });
});

describe("attention read and mutate routes", () => {
  /** An item as the sidecar's other modules write it, straight to the table. */
  async function insertItem(sessionKey: string, kind = "idle") {
    const [row] = await sql<{ id: string }[]>`
      INSERT INTO attention_items (source, session_key, kind, category, title)
      VALUES ('system', ${sessionKey}, ${kind}, 'general', 'Item') RETURNING id`;
    return row!.id;
  }

  it("lists every status without a filter, newest first, and ignores an unknown one", async () => {
    const first = await insertItem("s1");
    const second = await insertItem("s2");
    await app.request(`/api/attention/${first}`, {
      method: "PATCH",
      headers: bearer,
      body: JSON.stringify({ status: "dismissed" }),
    });

    for (const path of ["/api/attention", "/api/attention?status=bogus"]) {
      const res = await app.request(path, { headers: bearer });
      const rows = (await res.json()) as { id: string }[];
      expect(rows.map((r) => r.id)).toEqual([second, first]);
    }
    const dismissed = await app.request("/api/attention?status=dismissed", { headers: bearer });
    expect(((await dismissed.json()) as { id: string }[]).map((r) => r.id)).toEqual([first]);
  });

  it("returns the item's fields in camelCase", async () => {
    const id = await insertItem("s1");
    const res = await app.request("/api/attention", { headers: bearer });
    const [row] = (await res.json()) as Record<string, unknown>[];
    expect(Object.keys(row!).sort()).toEqual(
      [
        "id",
        "seq",
        "source",
        "sessionKey",
        "workspaceId",
        "kind",
        "category",
        "title",
        "body",
        "status",
        "navTarget",
        "risk",
        "payload",
        "createdAt",
        "updatedAt",
        "readAt",
        "resolvedAt",
      ].sort(),
    );
    expect(row!.id).toBe(id);
    expect(typeof row!.seq).toBe("number");
  });

  it("answers 404 for an item that doesn't exist and 400 for an unknown status", async () => {
    const missing = await app.request("/api/attention/00000000-0000-4000-8000-000000000000", {
      method: "PATCH",
      headers: bearer,
      body: JSON.stringify({ status: "read" }),
    });
    expect(missing.status).toBe(404);

    const id = await insertItem("s1");
    for (const status of ["pending", "bogus"]) {
      const res = await app.request(`/api/attention/${id}`, {
        method: "PATCH",
        headers: bearer,
        body: JSON.stringify({ status }),
      });
      expect(res.status).toBe(400);
    }
  });

  it("stamps readAt on read and resolvedAt on resolve", async () => {
    const id = await insertItem("s1");
    const read = await app.request(`/api/attention/${id}`, {
      method: "PATCH",
      headers: bearer,
      body: JSON.stringify({ status: "read" }),
    });
    const readRow = (await read.json()) as { status: string; readAt: string | null };
    expect(readRow.status).toBe("read");
    expect(readRow.readAt).not.toBeNull();

    const resolved = await app.request(`/api/attention/${id}`, {
      method: "PATCH",
      headers: bearer,
      body: JSON.stringify({ status: "resolved" }),
    });
    expect(((await resolved.json()) as { resolvedAt: string | null }).resolvedAt).not.toBeNull();
  });

  it("leaves a scope's questions pending when it is marked read", async () => {
    await insertItem("s1", "idle");
    const question = await insertItem("s1", "question");

    const read = await app.request("/api/attention/clear", {
      method: "POST",
      headers: bearer,
      body: JSON.stringify({ sessionKey: "s1", status: "read" }),
    });
    expect(((await read.json()) as unknown[]).length).toBe(1);

    const dismissed = await app.request("/api/attention/clear", {
      method: "POST",
      headers: bearer,
      body: JSON.stringify({ sessionKey: "s1", status: "dismissed" }),
    });
    expect(((await dismissed.json()) as { id: string }[]).map((r) => r.id)).toEqual([question]);
  });

  it("rejects a clear whose session key is too long", async () => {
    const res = await app.request("/api/attention/clear", {
      method: "POST",
      headers: bearer,
      body: JSON.stringify({ sessionKey: "k".repeat(257), status: "read" }),
    });
    expect(res.status).toBe(400);
  });

  it("streams a patched item to an open stream as an item frame", async () => {
    const id = await insertItem("s1");
    const abort = new AbortController();
    const res = await app.request("/api/attention/stream", {
      headers: bearer,
      signal: abort.signal,
    });
    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toContain("text/event-stream");
    const reader = res.body!.getReader();

    await app.request(`/api/attention/${id}`, {
      method: "PATCH",
      headers: bearer,
      body: JSON.stringify({ status: "read" }),
    });

    let text = "";
    while (!text.includes("\n\n")) {
      const { value, done } = await reader.read();
      if (done) break;
      text += new TextDecoder().decode(value);
    }
    abort.abort();
    const frame = text.split("\n\n")[0]!;
    expect(frame.startsWith("data: ")).toBe(true);
    const event = JSON.parse(frame.slice("data: ".length)) as {
      type: string;
      item: { id: string; status: string };
    };
    expect(event.type).toBe("item");
    expect(event.item.id).toBe(id);
    expect(event.item.status).toBe("read");
  });
});
