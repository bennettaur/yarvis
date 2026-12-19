import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { actAsDesktopApp } from "../test/desktopApp";
import {
  performNotificationAction,
  resetSentNotifications,
  sentNotifications,
} from "../test/notificationPlugin";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import type { AttentionItem } from "./attention";
import { markAttention, onAttentionNotificationClicked, useAttentionItems } from "./attentionStore";

function item(id: string, seq: number): AttentionItem {
  return {
    id,
    seq,
    source: "claude-hook",
    sessionKey: `ws-claude:${id}`,
    workspaceId: `w-${id}`,
    kind: "idle",
    category: "general",
    title: `Workspace ${id}`,
    body: "Waiting for your input",
    status: "pending",
    navTarget: { type: "workspace-claude", workspaceId: `w-${id}` },
    createdAt: "2026-07-12T00:00:00Z",
    updatedAt: "2026-07-12T00:00:00Z",
  };
}

// The live stream, fed by the test one frame at a time.
let pushFrame: ((frame: string) => void) | undefined;
async function* fakeStream(_path: string, { signal }: { signal: AbortSignal }) {
  const queue: string[] = [];
  let wake: (() => void) | undefined;
  pushFrame = (frame) => {
    queue.push(frame);
    wake?.();
  };
  while (!signal.aborted) {
    const next = queue.shift();
    if (next !== undefined) yield next;
    else
      await new Promise<void>((resolve) => {
        wake = resolve;
        signal.addEventListener("abort", () => resolve(), { once: true });
      });
  }
}

function Probe() {
  useAttentionItems();
  return null;
}

/** Streams `raised` in live and returns the id of the notification it sent. */
async function raise(raised: AttentionItem): Promise<number> {
  await waitFor(() => pushFrame !== undefined, "the live stream to open");
  const before = sentNotifications().length;
  pushFrame?.(JSON.stringify({ type: "item", item: raised }));
  await waitFor(() => sentNotifications().length > before, "the notification");
  const id = sentNotifications()[sentNotifications().length - 1].id;
  if (id === undefined) throw new Error("the notification was sent without an id");
  return id;
}

describe("clicking an attention item's notification", () => {
  let leaveDesktopApp: () => void;
  let unmount: (() => void) | undefined;
  let unsubscribe: (() => void) | undefined;

  beforeEach(async () => {
    leaveDesktopApp = actAsDesktopApp();
    resetSentNotifications();
    pushFrame = undefined;
    stubSidecarApi({
      sidecarFetch: (async (path: string) =>
        path.startsWith("/api/attention?")
          ? new Response("[]", { headers: { "Content-Type": "application/json" } })
          : new Response("{}", { headers: { "Content-Type": "application/json" } })) as never,
      streamSSE: fakeStream as never,
    });
    unmount = (await mountForInteraction(<Probe />, 0)).unmount;
  });
  afterEach(() => {
    unsubscribe?.();
    unmount?.();
    leaveDesktopApp();
  });
  afterAll(() => resetSidecarApi());

  it("hands the listener the item, still pending", async () => {
    const seen: [string, boolean][] = [];
    unsubscribe = onAttentionNotificationClicked((clicked, stillPending) =>
      seen.push([clicked.id, stillPending]),
    );
    const id = await raise(item("a", 1));

    performNotificationAction(id);

    expect(seen).toEqual([["a", true]]);
  });

  it("still hands over an item dealt with since, as no longer pending", async () => {
    const seen: [AttentionItem, boolean][] = [];
    unsubscribe = onAttentionNotificationClicked((clicked, stillPending) =>
      seen.push([clicked, stillPending]),
    );
    const raised = item("b", 2);
    const id = await raise(raised);
    await markAttention(raised.id, "read");

    performNotificationAction(id);

    expect(seen).toEqual([[raised, false]]);
  });

  it("keeps calling the other listeners when one throws", async () => {
    const seen: string[] = [];
    const quiet = console.error;
    console.error = () => {};
    const stopThrowing = onAttentionNotificationClicked(() => {
      throw new Error("boom");
    });
    unsubscribe = onAttentionNotificationClicked((clicked) => seen.push(clicked.id));
    try {
      performNotificationAction(await raise(item("c", 3)));
    } finally {
      stopThrowing();
      console.error = quiet;
    }

    expect(seen).toEqual(["c"]);
  });
});
