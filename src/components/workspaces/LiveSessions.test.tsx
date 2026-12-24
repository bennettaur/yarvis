import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { LiveSession } from "../../lib/liveSessions";
import { onOpenWorkspace } from "../../lib/nav";
import { clearResourceCache, primeCache } from "../../lib/resourceCache";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import LiveSessionsList from "./LiveSessionsList";
import WorkspaceSessions from "./WorkspaceSessions";

const AGENT: LiveSession = {
  workspaceId: "w1",
  workspaceName: "alpha",
  sessionKey: "ws-claude:w1",
  claudeSessionId: "s1",
  blocked: false,
  work: "delegating",
  lastAction: "Agent Explore",
  model: "claude-opus-5-5",
  contextTokens: 84_000,
  contextWindow: 200_000,
  subagents: [
    { id: "a1", agentType: "Explore", work: "research", lastAction: "Read a.rs", model: null },
  ],
};
const PANE: LiveSession = {
  ...AGENT,
  workspaceId: "w2",
  workspaceName: "beta",
  sessionKey: "ws:w2/tab/pane",
  claudeSessionId: "s2",
  work: null,
  lastAction: null,
  model: null,
  contextTokens: null,
  contextWindow: null,
  subagents: [],
};

let answer: () => Response;
let requested: string[] = [];
let unmount = () => {};

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

async function mount(element: Parameters<typeof mountForInteraction>[0]) {
  const mounted = await mountForInteraction(element, 0);
  unmount = mounted.unmount;
  return mounted.host;
}

beforeEach(() => {
  requested = [];
  answer = () => json([AGENT, PANE]);
  stubSidecarApi({
    sidecarFetch: async (path: string) => {
      requested.push(path);
      return answer();
    },
  });
});
afterEach(() => {
  unmount();
  clearResourceCache();
  localStorage.clear();
});
afterAll(resetSidecarApi);

describe("LiveSessionsList", () => {
  it("lists every session with its details and leaves out what isn't known", async () => {
    const host = await mount(createElement(LiveSessionsList));
    await waitFor(() => host.querySelectorAll("li button").length === 2, "both sessions");
    const rows = [...host.querySelectorAll("ul > li")].filter((li) => li.querySelector("button"));
    expect(rows[0]?.textContent).toContain("🤝 delegating");
    expect(rows[0]?.textContent).toContain("84k of 200k tokens (42%)");
    expect(rows[0]?.querySelector("ul")?.textContent).toBe("Explore🔎 researchRead a.rs");
    expect(rows[1]?.textContent).toBe("betaNo activity reported yetTerminal tab");
  });

  it("opens a session's own terminal", async () => {
    const opened: unknown[] = [];
    const stop = onOpenWorkspace((request) => opened.push(request));
    const host = await mount(createElement(LiveSessionsList));
    await waitFor(() => host.querySelectorAll("li button").length === 2, "both sessions");
    host.querySelectorAll<HTMLButtonElement>("li button")[1]?.click();
    stop();
    expect(opened).toEqual([{ id: "w2", focusSessionKey: "ws:w2/tab/pane" }]);
  });

  it("says when nothing is running, and when the read failed", async () => {
    answer = () => json([]);
    const empty = await mount(createElement(LiveSessionsList));
    await waitFor(() => !!empty.textContent?.includes("No Claude Code sessions"), "the empty text");
    unmount();
    clearResourceCache();
    answer = () => json({}, 500);
    const failed = await mount(createElement(LiveSessionsList));
    await waitFor(() => !!failed.textContent?.includes("live sessions failed: 500"), "the error");
  });
});

describe("WorkspaceSessions", () => {
  it("sums each session up in a line that opens into its subagents", async () => {
    answer = () => json([AGENT]);
    const host = await mount(createElement(WorkspaceSessions, { workspaceId: "w1" }));
    await waitFor(() => host.querySelector("button") !== null, "the summary");
    expect(requested).toEqual(["/api/workspaces/live-sessions?workspaceId=w1"]);
    expect(host.textContent).toBe("🤝 delegating · 1 subagent · claude-opus-5-5 · 42% context");
    host.querySelector("button")?.click();
    await waitFor(() => !!host.textContent?.includes("Read a.rs"), "the subagent");
    expect(host.querySelector("button")?.getAttribute("aria-expanded")).toBe("true");
  });

  it("stays open on a remount once the user opened it", async () => {
    answer = () => json([AGENT]);
    const first = await mount(createElement(WorkspaceSessions, { workspaceId: "w1" }));
    await waitFor(() => first.querySelector("button") !== null, "the summary");
    first.querySelector("button")?.click();
    await waitFor(() => !!first.textContent?.includes("Read a.rs"), "the subagent");
    unmount();
    const again = await mount(createElement(WorkspaceSessions, { workspaceId: "w1" }));
    await waitFor(() => !!again.textContent?.includes("Read a.rs"), "the subagent again");
  });

  it("goes away when the last session ends", async () => {
    answer = () => json([AGENT]);
    const host = await mount(createElement(WorkspaceSessions, { workspaceId: "w1" }));
    await waitFor(() => host.querySelector("button") !== null, "the summary");
    primeCache("workspaces:live-sessions:w1", []);
    await waitFor(() => host.querySelector("button") === null, "the line to go");
    expect(host.textContent).toBe("");
  });
});
