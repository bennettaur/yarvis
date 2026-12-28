import { afterAll, afterEach, expect, it } from "bun:test";
import type { AttentionItem } from "../../lib/attention";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

const question: AttentionItem = {
  id: "q1",
  seq: 1,
  source: "system",
  sessionKey: "heads-down:q1",
  workspaceId: null,
  kind: "info",
  category: "general",
  title: "Heads down has a question",
  body: null,
  status: "pending",
  navTarget: { type: "heads-down" },
  createdAt: "2026-01-01T00:00:00Z",
  updatedAt: "2026-01-01T00:00:00Z",
};

// Sends a frame down the open attention stream, as the server would.
let pushFrame: (data: string) => void = () => {};

stubSidecarApi({
  sidecarFetch: async (path: string) =>
    new Response(JSON.stringify(path.startsWith("/api/attention") ? [question] : []), {
      headers: { "content-type": "application/json" },
    }),
  // Sends one frame, then stays open until the store aborts it.
  streamSSE: async function* (_path: string, init: RequestInit = {}) {
    const aborted = new Promise<void>((resolve) => {
      init.signal?.addEventListener("abort", () => resolve());
    });
    const frame = new Promise<string>((resolve) => {
      pushFrame = resolve;
    });
    const next = await Promise.race([frame, aborted]);
    if (next) yield next;
    await aborted;
  },
});
afterAll(resetSidecarApi);

// Imported after the stub, so it reads the stubbed attention store.
const AppShell = (await import("./AppShell")).default;

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
});

it("marks Heads down on the nav rail until its question is settled", async () => {
  const noop = () => {};
  const mounted = await mountForInteraction(
    <AppShell
      tab="chat"
      onTabChange={noop}
      onOpenOmniChat={noop}
      onOpenClipboard={noop}
      attentionBarOpen={false}
      onToggleAttentionBar={noop}
      onOpenSetupGuide={noop}
      onStartTour={noop}
      attentionPending={false}
      attentionBar={null}
      floating={null}
    >
      {null}
    </AppShell>,
  );
  unmount = mounted.unmount;
  const label = () =>
    mounted.host.querySelector('[data-tour="heads-down"]')?.getAttribute("aria-label");
  await waitFor(() => label() !== "Heads down", "the dot");
  expect(label()).toBe("Heads down — 1 item needs your attention");

  // Also leaves the shared store empty for any later test file.
  pushFrame(JSON.stringify({ type: "item", item: { ...question, status: "dismissed" } }));
  await waitFor(() => label() === "Heads down", "the dot to clear");
});
