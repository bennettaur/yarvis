import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import type { ComponentProps } from "react";
import type { AttentionItem } from "../../lib/attention";
import type { ViewedScope } from "../../lib/attentionScope";
import { getAttentionSnapshot } from "../../lib/attentionStore";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

const patched: { path: string; body: string }[] = [];
const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });

// The live stream, fed by the test one frame at a time.
let pushFrame: ((frame: string) => void) | undefined;

stubSidecarApi({
  sidecarFetch: async (path: string, init: RequestInit = {}) => {
    if (init.method === "PATCH") {
      patched.push({ path, body: String(init.body) });
      return json({});
    }
    return json([]);
  },
  streamSSE: async function* (_path: string, init: RequestInit = {}) {
    const queue: string[] = [];
    let wake: (() => void) | undefined;
    pushFrame = (frame) => {
      queue.push(frame);
      wake?.();
    };
    init.signal?.addEventListener("abort", () => wake?.());
    while (!init.signal?.aborted) {
      const next = queue.shift();
      if (next !== undefined) yield next;
      else
        await new Promise<void>((resolve) => {
          wake = resolve;
        });
    }
  },
});

const { default: AttentionToasts, wantsToast } = await import("./AttentionToasts");

const item = (id: string, overrides: Partial<AttentionItem> = {}): AttentionItem => ({
  id,
  seq: 1,
  source: "chat-agent",
  sessionKey: null,
  workspaceId: null,
  kind: "action",
  category: "general",
  title: `Item ${id}`,
  body: "Look at this",
  status: "pending",
  navTarget: null,
  createdAt: "2026-01-01T00:00:00Z",
  updatedAt: "2026-01-01T00:00:00Z",
  ...overrides,
});

const send = (raised: AttentionItem) => pushFrame?.(JSON.stringify({ type: "item", item: raised }));

const focus = spyOn(document, "hasFocus");
let mounted: Awaited<ReturnType<typeof mountForInteraction>> | undefined;
let opened: string[] = [];
const neverOpensItself = () => false;

function toasts(props: Partial<ComponentProps<typeof AttentionToasts>> = {}) {
  return (
    <AttentionToasts
      barOpen={false}
      covered={false}
      opensItself={neverOpensItself}
      armingMs={0}
      onOpen={(clicked) => opened.push(clicked.id)}
      {...props}
    />
  );
}

async function mount(props?: Parameters<typeof toasts>[0]): Promise<HTMLElement> {
  mounted = await mountForInteraction(toasts(props), 0);
  await waitFor(() => pushFrame !== undefined, "the live stream to open");
  return mounted.host;
}

const click = (host: HTMLElement, label: string) => {
  const found = Array.from(host.querySelectorAll("button")).find(
    (b) => b.getAttribute("aria-label") === label || b.textContent?.startsWith(label),
  );
  if (!found) throw new Error(`no "${label}" button`);
  found.click();
};

const settle = () => new Promise((resolve) => setTimeout(resolve, 60));

beforeEach(() => {
  focus.mockReturnValue(true);
});

afterEach(() => {
  mounted?.unmount();
  mounted = undefined;
  pushFrame = undefined;
  opened = [];
  patched.length = 0;
});

afterAll(() => {
  focus.mockRestore();
  resetSidecarApi();
});

describe("AttentionToasts", () => {
  it("shows a new item, then drops it after a while without clearing it", async () => {
    const host = await mount({ durationMs: 60 });
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the toast");
    await waitFor(() => !host.textContent?.includes("Item a"), "the toast to time out");
    expect(patched).toEqual([]);
  });

  it("waits for the user to come back before counting down", async () => {
    focus.mockReturnValue(false);
    const host = await mount({ durationMs: 20 });
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the toast");
    // Several times the toast's duration.
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(host.textContent).toContain("Item a");

    focus.mockReturnValue(true);
    window.dispatchEvent(new Event("focus"));
    await waitFor(() => !host.textContent?.includes("Item a"), "the toast to time out");
  });

  it("goes away when the item is dealt with elsewhere", async () => {
    const host = await mount();
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the toast");
    send(item("a", { status: "resolved" }));
    await waitFor(() => !host.textContent?.includes("Item a"), "the toast to go");
  });

  it("shows nothing while the bar is open, nor for what arrived meanwhile", async () => {
    const host = await mount({ barOpen: true });
    send(item("a"));
    await waitFor(() => getAttentionSnapshot().length === 1, "the item to arrive");
    mounted?.rerender(toasts());
    await settle();
    send(item("b"));
    await waitFor(() => host.textContent?.includes("Item b") === true, "the second toast");
    expect(host.textContent).not.toContain("Item a");

    mounted?.rerender(toasts({ barOpen: true }));
    await waitFor(() => host.querySelector("section") === null, "the toasts to go");
    mounted?.rerender(toasts());
    await settle();
    expect(host.querySelector("section")).toBeNull();
  });

  it("holds the countdown under an overlay and under the pointer", async () => {
    const host = await mount({ durationMs: 20, covered: true });
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the toast");
    await settle();
    expect(host.textContent).toContain("Item a");

    const over = (type: string) =>
      host.querySelector("section")?.dispatchEvent(new MouseEvent(type, { bubbles: true }));
    over("mouseover");
    mounted?.rerender(toasts({ durationMs: 20 }));
    await settle();
    expect(host.textContent).toContain("Item a");
    over("mouseout");
    await waitFor(() => host.querySelector("section") === null, "the toast to time out");
  });

  it("leaves out an item whose dialog opens by itself", async () => {
    const opensA = (arrived: AttentionItem) => arrived.id === "a";
    const host = await mount({ opensItself: opensA });
    send(item("a"));
    send(item("b"));
    await waitFor(() => host.textContent?.includes("Item b") === true, "the other toast");
    expect(host.textContent).not.toContain("Item a");
  });

  it("leaves out an item the open page shows, and drops its toast on moving there", async () => {
    const host = await mount();
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the toast");
    mounted?.rerender(toasts({ shownOnPage: (raised) => raised.id !== "c" }));
    await waitFor(() => !host.textContent?.includes("Item a"), "the toast to go");
    send(item("b"));
    send(item("c"));
    await waitFor(() => host.textContent?.includes("Item c") === true, "the other toast");
    expect(host.textContent).not.toContain("Item b");
    // Leaving the page: what arrived there was already shown, so only the older toast returns.
    mounted?.rerender(toasts());
    await waitFor(() => host.textContent?.includes("Item a") === true, "the older toast");
    expect(host.textContent).not.toContain("Item b");
  });

  it("shows an item raised again once", async () => {
    const host = await mount();
    send(item("a"));
    send(item("a", { status: "resolved" }));
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the toast");
    await settle();
    expect(host.querySelectorAll("section")).toHaveLength(1);
  });

  it("ignores the second click when the next toast moves under it", async () => {
    const host = await mount({ armingMs: 50 });
    send(item("a", { kind: "message" }));
    send(item("b", { kind: "message" }));
    await waitFor(() => host.querySelectorAll("section").length === 2, "both notes");
    await waitFor(() => {
      Array.from(host.querySelectorAll("button"))
        .filter((b) => b.textContent === "Mark read")
        .pop()
        ?.click();
      return patched.length > 0;
    }, "the first note to be marked read");
    await waitFor(() => host.querySelectorAll("section").length === 1, "one note to go");
    click(host, "Mark read");
    expect(patched.map((p) => p.path)).toEqual(["/api/attention/b"]);
  });

  it("keeps to the three newest", async () => {
    const host = await mount();
    for (const id of ["a", "b", "c", "d"]) send(item(id));
    await waitFor(() => host.textContent?.includes("Item d") === true, "the newest toast");
    expect(host.querySelectorAll("section")).toHaveLength(3);
    expect(host.textContent).not.toContain("Item a");
  });

  it("opens the item, hides without clearing, and marks a note read", async () => {
    const host = await mount();
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the first toast");
    click(host, "Item a");
    await waitFor(() => host.querySelector("section") === null, "the opened toast to go");
    expect(opened).toEqual(["a"]);

    send(item("b"));
    await waitFor(() => host.textContent?.includes("Item b") === true, "the second toast");
    click(host, "Hide notification");
    await waitFor(() => host.querySelector("section") === null, "the hidden toast to go");
    expect(patched).toEqual([]);

    send(item("c", { kind: "message" }));
    await waitFor(() => host.textContent?.includes("Item c") === true, "the note");
    click(host, "Mark read");
    await waitFor(() => patched.length === 1, "the note to be marked read");
    expect(patched[0]).toEqual({ path: "/api/attention/c", body: '{"status":"read"}' });
  });

  it("ignores a click that lands as it appears", async () => {
    const host = await mount({ armingMs: 60_000 });
    send(item("a"));
    await waitFor(() => host.textContent?.includes("Item a") === true, "the toast");
    click(host, "Item a");
    click(host, "Hide notification");
    expect(opened).toEqual([]);
    expect(host.textContent).toContain("Item a");
  });
});

describe("wantsToast", () => {
  const session = "ws:w1/t1/p1";
  const scope = (overrides: Partial<ViewedScope> = {}): ViewedScope => ({
    workspaceId: null,
    sessionKeys: new Set(),
    focused: true,
    ...overrides,
  });

  it("covers asks and notes from anywhere off screen", () => {
    const prompt = item("p", { source: "claude-hook", kind: "permission", sessionKey: session });
    expect(wantsToast(scope(), prompt)).toBe(true);
    expect(wantsToast(scope(), item("m", { kind: "message" }))).toBe(true);
  });

  it("leaves heads-down approvals and merges to their own pop-ups", () => {
    const approval = item("h", {
      source: "system",
      kind: "permission",
      sessionKey: "heads-down:q1",
    });
    const merge = item("m", {
      source: "system",
      kind: "info",
      sessionKey: "heads-down-merge:1",
      payload: { headsDownMerge: { repo: "o/r", number: 1, title: null, risk: "low", why: "ok" } },
    });
    expect(wantsToast(scope(), approval)).toBe(false);
    expect(wantsToast(scope(), merge)).toBe(false);
  });

  it("skips what is on screen, unless it needs an answer", () => {
    const viewing = scope({ sessionKeys: new Set([session]) });
    const from = { source: "claude-hook", sessionKey: session, workspaceId: "w1" } as const;
    expect(wantsToast(viewing, item("i", { ...from, kind: "idle" }))).toBe(false);
    expect(wantsToast(viewing, item("p", { ...from, kind: "permission" }))).toBe(true);
  });
});
