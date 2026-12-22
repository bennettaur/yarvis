import { afterAll, afterEach, describe, expect, it } from "bun:test";
import type { AttentionItem } from "../../lib/attention";
import { mountForInteraction, renderToHtml, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

let pending: AttentionItem[] = [];
// Sends a frame down the open attention stream, as the server would.
let pushFrame: (data: string) => void = () => {};

const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });

stubSidecarApi({
  getHealth: async () => ({
    status: "ok",
    service: "sidecar",
    uptimeMs: 0,
    ready: true,
    phase: "ready" as const,
  }),
  sidecarFetch: async (path: string) =>
    path.startsWith("/api/attention") ? json(pending) : json([]),
  // Stays open until the store aborts it, so a test can stream items in.
  streamSSE: async function* (_path: string, init: RequestInit = {}) {
    const queue: string[] = [];
    let wake = () => {};
    pushFrame = (data) => {
      queue.push(data);
      wake();
    };
    init.signal?.addEventListener("abort", () => wake());
    while (!init.signal?.aborted) {
      const next = queue.shift();
      if (next !== undefined) {
        yield next;
        continue;
      }
      await new Promise<void>((resolve) => {
        wake = resolve;
      });
    }
  },
});

afterAll(() => {
  resetSidecarApi();
});

const TopBar = (await import("./TopBar")).default;
// Imported after the stub, like TopBar: Bun can load a fresh copy of a module
// that depends on a mocked one, and this has to be the copy TopBar reads.
const { loadAttentionAnimation } = await import("../../lib/attentionAnimation");

const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
});

const item = (id: string, seq: number): AttentionItem => ({
  id,
  seq,
  source: "claude-hook",
  sessionKey: null,
  workspaceId: `ws-${id}`,
  kind: "permission",
  category: "general",
  title: "Permission needed",
  body: null,
  status: "pending",
  navTarget: null,
  createdAt: "2026-01-01T00:00:00Z",
  updatedAt: "2026-01-01T00:00:00Z",
});

describe("TopBar attention animation", () => {
  it("sweeps the bar and rings the bell while something is pending", async () => {
    pending = [item("a", 2), item("b", 1)];
    const html = await renderToHtml(
      <TopBar title="Chat" attentionBarOpen={false} onToggleAttentionBar={() => {}} />,
    );

    expect(html).toContain('data-testid="attention-sweep"');
    expect(html).toContain("yarvis-bell-ring");
  });

  it("restarts the sweep and the bell when a newer item arrives, and only then", async () => {
    pending = [item("a", 2)];
    const mounted = await mountForInteraction(
      <TopBar title="Chat" attentionBarOpen={false} onToggleAttentionBar={() => {}} />,
    );
    unmount = mounted.unmount;
    const sweep = () => mounted.host.querySelector('[data-testid="attention-sweep"]');
    const bell = () => mounted.host.querySelector("svg");
    const firstSweep = sweep();
    const firstBell = bell();
    expect(firstSweep).not.toBeNull();

    // An update to an item already on screen keeps the cycle running as it was.
    pushFrame(JSON.stringify({ type: "item", item: { ...item("a", 2), title: "Edited" } }));
    await settle();
    expect(sweep()).toBe(firstSweep);
    expect(bell()).toBe(firstBell);

    pushFrame(JSON.stringify({ type: "item", item: item("c", 5) }));
    await settle();
    expect(sweep()).not.toBeNull();
    expect(sweep()).not.toBe(firstSweep);
    expect(bell()).not.toBe(firstBell);

    // Clearing the newest item leaves an older one as the newest; that is no
    // reason to announce again.
    const afterArrival = sweep();
    pushFrame(JSON.stringify({ type: "item", item: { ...item("c", 5), status: "dismissed" } }));
    await settle();
    expect(sweep()).toBe(afterArrival);
  });

  it("toggles the attention bar and says whether it is open", async () => {
    let toggles = 0;
    const bar = (open: boolean) => (
      <TopBar title="Chat" attentionBarOpen={open} onToggleAttentionBar={() => toggles++} />
    );
    const mounted = await mountForInteraction(bar(false));
    unmount = mounted.unmount;
    const bell = mounted.host.querySelector<HTMLButtonElement>('[aria-label^="Attention"]');
    expect(bell?.getAttribute("aria-expanded")).toBe("false");
    bell?.click();
    expect(toggles).toBe(1);
    mounted.rerender(bar(true));
    await waitFor(() => bell?.getAttribute("aria-expanded") === "true", "the open state");
  });

  it("keeps the count but neither sweeps nor rings when the animation is turned off", async () => {
    pending = [item("a", 2)];
    loadAttentionAnimation(false);
    try {
      const html = await renderToHtml(
        <TopBar title="Chat" attentionBarOpen={false} onToggleAttentionBar={() => {}} />,
      );
      expect(html).not.toContain('data-testid="attention-sweep"');
      expect(html).not.toContain("yarvis-bell-ring");
      expect(html).toContain("Attention: 1 pending");
    } finally {
      loadAttentionAnimation(null);
    }
  });

  // Runs last so the shared store is left empty for any later test file.
  it("stays still when nothing is pending", async () => {
    pending = [];
    const html = await renderToHtml(
      <TopBar title="Chat" attentionBarOpen={false} onToggleAttentionBar={() => {}} />,
    );

    expect(html).not.toContain('data-testid="attention-sweep"');
    expect(html).not.toContain("yarvis-bell-ring");
  });
});
