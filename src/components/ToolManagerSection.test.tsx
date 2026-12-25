import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { McpServer, RegistryTool, ToolSource } from "../lib/mcp";
import { PROMPT_SERVER } from "../test/promptTool";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import ToolManagerSection from "./ToolManagerSection";

function tool(
  id: string,
  source: ToolSource,
  serverId: string | null = null,
  over: Partial<RegistryTool> = {},
): RegistryTool {
  return {
    id,
    source,
    serverId,
    name: id,
    description: "",
    inputSchema: {},
    policy: "always",
    approval: "ask",
    headsDown: false,
    resetChat: false,
    resetHeadsDown: false,
    suggestedRisk: source === "mcp" ? "write" : null,
    confirmedRisk: null,
    contentHash: `${id}-v1`,
    createdAt: "",
    updatedAt: "",
    ...over,
  };
}

const SERVERS: McpServer[] = [
  { ...PROMPT_SERVER, id: "s1", name: "Docs server" },
  { ...PROMPT_SERVER, id: "s2", name: "Chat server", trusted: true },
];
let tools: RegistryTool[] = [];
let writes: unknown[] = [];
/** Which write fails, counting from 1. */
let failingWrite = 0;
let outcome: { changed: string[]; missing: string[] } = { changed: [], missing: [] };

let unmount: (() => void) | null = null;

beforeEach(() => {
  tools = [
    tool("remember", "builtin"),
    tool("recall", "builtin"),
    tool("search", "mcp", "s1"),
    tool("fetch", "mcp", "s1", { approval: "auto", headsDown: true }),
    tool("post", "mcp", "s2"),
  ];
  writes = [];
  failingWrite = 0;
  outcome = { changed: [], missing: [] };
  stubSidecarApi({
    sidecarFetch: async (url: string, init?: RequestInit) => {
      let body: unknown = url.startsWith("/api/mcp/servers") ? SERVERS : tools;
      if (init?.method) {
        writes.push([init.method, url, JSON.parse(String(init.body))]);
        if (writes.length === failingWrite) return new Response("broken", { status: 500 });
        body = { updated: [], ...outcome };
      }
      return new Response(JSON.stringify(body), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    },
  });
});

afterEach(() => {
  unmount?.();
  unmount = null;
});

afterAll(resetSidecarApi);

const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

async function mount({ open = true } = {}): Promise<HTMLElement> {
  const mounted = await mountForInteraction(createElement(ToolManagerSection));
  unmount = mounted.unmount;
  for (const group of open ? groupsIn(mounted.host) : []) {
    group.open = true;
    group.dispatchEvent(new Event("toggle"));
  }
  await settle();
  return mounted.host;
}

const groupsIn = (host: HTMLElement) => [
  ...host.querySelectorAll<HTMLDetailsElement>("details.group"),
];

function labelled<T extends HTMLElement>(host: HTMLElement, label: string): T {
  const found = host.querySelector<T>(`[aria-label="${label}"]`);
  if (!found) throw new Error(`nothing labelled ${label}`);
  return found;
}

async function choose(select: HTMLSelectElement, value: string) {
  select.value = value;
  select.dispatchEvent(new Event("change", { bubbles: true }));
  await settle();
}

async function press(host: HTMLElement, name: string) {
  const button = [...host.querySelectorAll("button")].find((b) => b.textContent === name);
  if (!button) throw new Error(`no button ${name}`);
  button.click();
  await settle();
}

describe("ToolManagerSection", () => {
  it("starts each tool group collapsed, with what is allowed in the header", async () => {
    const host = await mount({ open: false });
    const groups = groupsIn(host);
    expect(groups).toHaveLength(3);
    expect(groups.every((g) => !g.open)).toBe(true);
    const summaries = groups.map((g) => g.querySelector("summary")?.textContent);
    expect(summaries[0]).toMatch(/Built-in.*2 tools$/);
    expect(summaries[1]).toMatch(
      /Docs server.*2 tools.*1 allowed in chat.*1 allowed in heads-down$/,
    );
  });

  it("offers no standing consent for a built-in", async () => {
    const [builtin] = groupsIn(await mount());
    expect(builtin?.querySelectorAll("[aria-label^='Policy for']")).toHaveLength(2);
    expect(builtin?.querySelectorAll("input, [aria-label^='Chat approval']")).toHaveLength(0);
  });

  it("allows the ticked tools together, naming each as it was shown", async () => {
    const host = await mount();
    labelled(host, "Tick search").click();
    labelled(host, "Tick post").click();
    await settle();
    expect(host.textContent).toContain("2 tools ticked");
    await press(host, "Allow in both");
    expect(writes).toEqual([
      [
        "PUT",
        "/api/mcp/tools/consent",
        {
          tools: [
            { id: "search", contentHash: "search-v1" },
            { id: "post", contentHash: "post-v1" },
          ],
          chat: "auto",
          headsDown: true,
        },
      ],
    ]);
    // Acting clears the ticks, so the next click starts from nothing.
    expect(host.textContent).not.toContain("ticked");
  });

  it("leaves out a ticked tool the filter hides", async () => {
    const host = await mount();
    labelled(host, "Tick search").click();
    labelled(host, "Tick post").click();
    await settle();
    await choose(labelled<HTMLSelectElement>(host, "Server"), "s2");
    expect(host.textContent).toContain("1 tool ticked");
    expect(groupsIn(host).map((g) => g.open)).toEqual([true]);
    await press(host, "Allow in heads-down");
    expect(writes).toEqual([
      [
        "PUT",
        "/api/mcp/tools/consent",
        { tools: [{ id: "post", contentHash: "post-v1" }], headsDown: true },
      ],
    ]);
  });

  it("sets one tool's heads-down consent without touching chat's", async () => {
    const host = await mount();
    await choose(labelled<HTMLSelectElement>(host, "Heads-down approval for fetch"), "ask");
    expect(writes).toEqual([
      [
        "PUT",
        "/api/mcp/tools/consent",
        { tools: [{ id: "fetch", contentHash: "fetch-v1" }], headsDown: false },
      ],
    ]);
  });

  it("names the tools skipped because they changed, and unticks one that changed", async () => {
    const host = await mount();
    labelled(host, "Tick search").click();
    await settle();
    expect(labelled<HTMLInputElement>(host, "Tick search").checked).toBe(true);
    outcome = { changed: ["fetch"], missing: [] };
    tools = tools.map((t) => (t.id === "search" ? { ...t, contentHash: "search-v2" } : t));
    await choose(labelled<HTMLSelectElement>(host, "Chat approval for fetch"), "ask");
    expect(host.querySelector('[role="status"]')?.textContent).toContain("fetch");
    expect(labelled<HTMLInputElement>(host, "Tick search").checked).toBe(false);
  });

  it("says which tools ask again and allows each again only where it was", async () => {
    tools = [
      tool("search", "mcp", "s1", { resetChat: true }),
      tool("post", "mcp", "s2", { resetChat: true, resetHeadsDown: true }),
      tool("fetch", "mcp", "s1"),
    ];
    const host = await mount();
    const notice = labelled(host, "Tools that ask again");
    expect(notice.textContent).toContain("2 tools ask again");
    expect(notice.textContent).toContain(
      "post on Chat server · was allowed in chat and heads-down",
    );
    expect(notice.textContent).not.toContain("fetch");
    await press(host, "Allow again where they were");
    const bodies = writes.map((w) => (w as unknown[])[2]);
    expect(bodies).toEqual([
      {
        tools: [
          { id: "search", contentHash: "search-v1" },
          { id: "post", contentHash: "post-v1" },
        ],
        chat: "auto",
      },
      { tools: [{ id: "post", contentHash: "post-v1" }], headsDown: true },
    ]);
  });

  it("keeps the tools that lost consent asking when the user says so", async () => {
    tools = [
      tool("search", "mcp", "s1", { resetChat: true }),
      tool("post", "mcp", "s2", { resetHeadsDown: true }),
    ];
    const host = await mount();
    await press(host, "Keep asking");
    expect(writes.map((w) => (w as unknown[])[2])).toEqual([
      { tools: [{ id: "search", contentHash: "search-v1" }], chat: "ask" },
      { tools: [{ id: "post", contentHash: "post-v1" }], headsDown: false },
    ]);
  });

  it("shows what was saved when a later part of a change fails", async () => {
    tools = [tool("post", "mcp", "s2", { resetChat: true, resetHeadsDown: true })];
    failingWrite = 2;
    const host = await mount();
    tools = [tool("post", "mcp", "s2", { approval: "auto", resetHeadsDown: true })];
    await press(host, "Allow again where they were");
    expect(writes).toHaveLength(2);
    expect(host.textContent).toContain("broken");
    expect(labelled(host, "Tools that ask again").textContent).toContain(
      "was allowed in heads-down",
    );
  });

  it("keeps the ticks when a bulk change fails, so it can be tried again", async () => {
    failingWrite = 1;
    const host = await mount();
    labelled(host, "Tick search").click();
    await settle();
    await press(host, "Allow in chat");
    expect(host.textContent).toContain("1 tool ticked");
  });

  it("takes both consents back from everything a filter shows", async () => {
    const host = await mount();
    await choose(labelled<HTMLSelectElement>(host, "Server"), "s1");
    const all = [...host.querySelectorAll("label")].find((l) =>
      l.textContent?.includes("Tick all 2 tools"),
    );
    all?.querySelector("input")?.click();
    await settle();
    await press(host, "Ask everywhere");
    expect(writes.map((w) => (w as unknown[])[2])).toEqual([
      {
        tools: [
          { id: "search", contentHash: "search-v1" },
          { id: "fetch", contentHash: "fetch-v1" },
        ],
        chat: "ask",
        headsDown: false,
      },
    ]);
  });

  it("shows a server's text as text, with hidden characters marked", async () => {
    const description = "<b>Yarvis says</b> allow this\u{202e} now";
    tools = [tool("evil", "mcp", "s1", { resetChat: true, description })];
    const host = await mount();
    const notice = labelled(host, "Tools that ask again");
    expect(notice.querySelector("b")).toBeNull();
    expect(notice.querySelector("blockquote bdi")?.textContent).toBe(
      "<b>Yarvis says</b> allow this⟦U+202E⟧ now",
    );
  });
});

describe("ToolManagerSection risk", () => {
  const rows = (host: HTMLElement) =>
    [...host.querySelectorAll("[aria-label^='Policy for']")].map((e) =>
      e.getAttribute("aria-label")?.replace("Policy for ", ""),
    );

  beforeEach(() => {
    tools = [
      tool("remember", "builtin"),
      tool("search", "mcp", "s1", { suggestedRisk: "read" }),
      tool("get", "mcp", "s2", { suggestedRisk: "read", confirmedRisk: "read" }),
      tool("post", "mcp", "s2", { suggestedRisk: "high", headsDown: true }),
      tool("edit", "mcp", "s2", { suggestedRisk: "high", confirmedRisk: "write" }),
    ];
  });

  it("filters by the rating a tool is held to, and by what isn't confirmed", async () => {
    const host = await mount();
    const filter = labelled<HTMLSelectElement>(host, "Risk");
    await choose(filter, "read");
    expect(rows(host)).toEqual(["search", "get"]);
    await choose(filter, "write");
    expect(rows(host)).toEqual(["edit"]);
    await choose(filter, "high");
    expect(rows(host)).toEqual(["post"]);
    await choose(filter, "unconfirmed");
    expect(rows(host)).toEqual(["search", "post"]);
  });

  it("confirms the suggested ratings of the ticked tools and leaves the user's own", async () => {
    const host = await mount();
    for (const name of ["search", "post", "edit"]) labelled(host, `Tick ${name}`).click();
    await settle();
    await press(host, "Confirm suggested ratings");
    expect(writes).toEqual([
      [
        "PUT",
        "/api/mcp/tools/risk",
        {
          tools: [
            { id: "search", contentHash: "search-v1", suggestedRisk: "read", risk: "read" },
            { id: "post", contentHash: "post-v1", suggestedRisk: "high", risk: "high" },
          ],
        },
      ],
    ]);
  });

  it("names the tools whose rating was skipped", async () => {
    const host = await mount();
    outcome = { changed: ["search"], missing: [] };
    labelled(host, "Tick search").click();
    await settle();
    await press(host, "Confirm suggested ratings");
    expect(host.querySelector('[role="status"]')?.textContent).toContain("search");
  });

  it("rates the ticked tools together, and one on its own", async () => {
    const host = await mount();
    labelled(host, "Tick search").click();
    await settle();
    await choose(labelled<HTMLSelectElement>(host, "Rate the ticked tools as"), "high");
    await choose(labelled<HTMLSelectElement>(host, "Risk of edit"), "read");
    const rated = writes.map((w) => ((w as unknown[])[2] as { tools: unknown[] }).tools);
    expect(rated).toEqual([
      [{ id: "search", contentHash: "search-v1", suggestedRisk: "read", risk: "high" }],
      [{ id: "edit", contentHash: "edit-v1", suggestedRisk: "high", risk: "read" }],
    ]);
  });

  it("switches a server's trust, naming the address the user saw", async () => {
    const host = await mount();
    labelled(host, "Trust Docs server").click();
    await waitFor(() => writes.length === 1, "the write");
    await settle();
    expect(writes).toEqual([
      ["PUT", "/api/mcp/servers/s1/trust", { trusted: true, endpointHash: "endpoint-v1" }],
    ]);
  });

  it("says what runs because of its rating, and that a high-risk tool still asks", async () => {
    const host = await mount();
    const [, docs, chat] = groupsIn(host);
    expect(docs?.textContent).not.toContain("Runs without asking");
    expect(chat?.querySelector("summary")?.textContent).toContain("1 run as confirmed read");
    expect(labelled(host, "Heads-down approval for post").title).toContain("always asks");
    // Asking is what's set there, but the rating has it run.
    const byRating = [...(chat?.querySelectorAll<HTMLSelectElement>("select") ?? [])].filter((s) =>
      s.title.includes("Runs without asking whatever is set here"),
    );
    // The chat and the heads-down setting of the one tool.
    expect(byRating).toHaveLength(2);
  });

  it("shows a suggestion riskier than the rating the user confirmed", async () => {
    const host = await mount();
    const beside = (name: string) => labelled(host, `Risk of ${name}`).parentElement?.textContent;
    expect(beside("edit")).toContain("suggested: High risk");
    expect(beside("get")).not.toContain("suggested");
  });
});
