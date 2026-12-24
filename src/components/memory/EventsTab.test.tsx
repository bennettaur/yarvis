import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { quickRange, rangeBounds } from "../../lib/eventRange";
import { mountForInteraction, renderToHtml, textOf, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

const EVENTS = [
  {
    id: "e1",
    type: "pr.approved",
    source: "github",
    payload: { ref: "gh:me/app/12" },
    occurredAt: "2026-08-24T14:00:00.000Z",
    processedAt: null,
    createdAt: "2026-08-24T14:00:00.000Z",
  },
  {
    id: "e2",
    type: "workspace.archived",
    source: "workspaces",
    payload: { name: "events consolidation" },
    occurredAt: "2026-08-24T13:00:00.000Z",
    processedAt: "2026-08-24T16:00:00.000Z",
    createdAt: "2026-08-24T13:00:00.000Z",
  },
];

/** Records the query strings the tab asks for, so paging can be asserted. */
const requested: string[] = [];

stubSidecarApi({
  getHealth: async () => ({
    status: "ok",
    service: "sidecar",
    uptimeMs: 0,
    ready: true,
    phase: "ready" as const,
  }),
  getStatus: async () => ({
    service: "sidecar",
    databaseConfigured: true,
    providers: { anthropic: false, gemini: false, cerebras: false, huggingface: false },
  }),
  getDbHealth: async () => ({ configured: true, reachable: true }),
  streamSSE: async function* streamSSE() {},
  sidecarFetch: async (path: string) => {
    requested.push(path);
    const body = path.includes("/api/events/types")
      ? { types: ["pr.approved", "pr.viewed", "workspace.archived", "task.created"] }
      : { items: EVENTS, total: 120, limit: 50, offset: 0 };
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  },
});

const EventsTab = (await import("./EventsTab")).default;

describe("EventsTab", () => {
  it("lists events with their type, source and payload", async () => {
    const text = textOf(await renderToHtml(createElement(EventsTab)));
    expect(text).toContain("pr.approved");
    expect(text).toContain("github");
    expect(text).toContain("gh:me/app/12");
    expect(text).toContain("workspace.archived");
  });

  it("reports the page position out of the full total", async () => {
    const text = textOf(await renderToHtml(createElement(EventsTab)));
    expect(text).toContain("of 120");
  });

  it("marks an event the consolidation job has not folded in yet", async () => {
    const html = await renderToHtml(createElement(EventsTab));
    // Exactly one of the two fixtures is unprocessed.
    expect(html.match(/>new</g)).toHaveLength(1);
  });

  it("offers a filter per event domain rather than per type", async () => {
    const html = await renderToHtml(createElement(EventsTab));
    for (const domain of ["pr", "workspace", "task"]) {
      expect(html).toContain(`value="${domain}"`);
    }
    // Domains, not the four raw types.
    expect(html).not.toContain('value="pr.approved"');
  });

  it("asks for a bounded page", async () => {
    requested.length = 0;
    await renderToHtml(createElement(EventsTab));
    expect(requested.some((path) => path.includes("limit=50&offset=0"))).toBe(true);
  });
});

describe("EventsTab date range", () => {
  let unmount = () => {};
  afterEach(() => unmount());

  async function mount() {
    const mounted = await mountForInteraction(createElement(EventsTab));
    unmount = mounted.unmount;
    const { host } = mounted;
    const button = (label: string) => {
      const found = [...host.querySelectorAll("button")].find((b) => b.textContent === label);
      if (!found) throw new Error(`no ${label} button`);
      return found;
    };
    const [from, to] = host.querySelectorAll<HTMLInputElement>('input[type="datetime-local"]');
    return { host, button, from, to };
  }

  const lastQuery = () => new URLSearchParams(requested[requested.length - 1]?.split("?")[1]);

  it("applies a quick range from the first page, and clears it", async () => {
    const { button, from, to } = await mount();
    button("Older").click();
    await waitFor(() => lastQuery().get("offset") === "50", "the second page");

    button("Yesterday").click();
    const bounds = rangeBounds(quickRange("yesterday"));
    await waitFor(() => lastQuery().get("since") === bounds.since, "yesterday's events");
    expect(lastQuery().get("before")).toBe(bounds.before ?? null);
    expect(lastQuery().get("offset")).toBe("0");
    expect(from.value).toBe(quickRange("yesterday").from);

    button("Clear").click();
    await waitFor(() => button("Clear").disabled, "the range to clear");
    expect([from.value, to.value]).toEqual(["", ""]);
  });

  it("explains a reversed range instead of asking for it", async () => {
    const { host, from, to } = await mount();
    typeInto(from, "2026-03-03T10:00");
    await waitFor(() => lastQuery().has("since"), "the start to apply");
    requested.length = 0;

    typeInto(to, "2026-03-03T09:00");
    await waitFor(() => host.querySelector('[role="alert"]') !== null, "the message");
    expect(host.textContent).toContain("The end of the range is before its start.");
    expect(host.textContent).not.toContain("gh:me/app/12");
    expect(requested).toEqual([]);
  });
});

afterAll(resetSidecarApi);
