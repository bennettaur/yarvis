import { afterAll, afterEach, describe, expect, it } from "bun:test";
import type { AttentionItem } from "../lib/attention";
import type { PendingApproval } from "../lib/chat";
import { usePublishOffscreenApprovals } from "../lib/offscreenApprovals";
import { mountForInteraction, textOf, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

let pending: AttentionItem[] = [];
const json = (body: unknown) =>
  new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });

stubSidecarApi({
  sidecarFetch: async (path: string) =>
    path.startsWith("/api/attention") ? json(pending) : json([]),
  // Open until the store aborts it; these tests hydrate only.
  streamSSE: async function* (_path: string, init: RequestInit = {}) {
    await new Promise<void>((resolve) => init.signal?.addEventListener("abort", () => resolve()));
  },
});

const FloatingApprovals = (await import("./FloatingApprovals")).default;

const call: PendingApproval = {
  id: "call-1",
  toolId: "mcp:server-uuid:search_pages",
  reason: null,
  name: "search_pages",
  server: "Notion",
  args: { query: "roadmap" },
};

function headsDownItem(overrides: Partial<AttentionItem> = {}): AttentionItem {
  return {
    id: "att-1",
    seq: 1,
    source: "system",
    sessionKey: "heads-down:q-1",
    workspaceId: null,
    kind: "permission",
    category: "general",
    title: "Heads down needs your approval",
    body: "Merge bennettaur/yarvis#1",
    status: "pending",
    navTarget: { type: "heads-down" },
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-01T00:00:00Z",
    ...overrides,
  };
}

/** Stands in for a chat thread that publishes its waiting calls. */
function Thread({
  onScreen,
  approvals,
  answered,
}: {
  onScreen: boolean;
  approvals: PendingApproval[];
  answered: Array<[string, boolean]>;
}) {
  usePublishOffscreenApprovals({
    key: "thread",
    label: "Chat",
    approvals,
    onScreen,
    respond: (id, ok) => answered.push([id, ok]),
  });
  return null;
}

function Shell(props: {
  onScreen: boolean;
  approvals: PendingApproval[];
  answered: Array<[string, boolean]>;
  hideHeadsDown?: boolean;
  opened?: AttentionItem[];
}) {
  return (
    <>
      <Thread {...props} />
      <FloatingApprovals
        hideHeadsDown={props.hideHeadsDown}
        onOpenHeadsDown={(item) => props.opened?.push(item)}
      />
    </>
  );
}

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
  pending = [];
});

afterAll(() => {
  resetSidecarApi();
});

describe("FloatingApprovals", () => {
  it("floats a waiting call only while its chat is off screen", async () => {
    const answered: Array<[string, boolean]> = [];
    const mounted = await mountForInteraction(
      <Shell onScreen={true} approvals={[call]} answered={answered} />,
    );
    unmount = mounted.unmount;
    expect(textOf(mounted.host.innerHTML)).not.toContain("search_pages");

    mounted.rerender(<Shell onScreen={false} approvals={[call]} answered={answered} />);
    await waitFor(() => textOf(mounted.host.innerHTML).includes("Chat is waiting on you"));
    expect(textOf(mounted.host.innerHTML)).toContain("search_pages on Notion");
    // It appeared on its own, so it ignores clicks for a moment.
    expect(mounted.host.querySelector("[inert]")).not.toBeNull();
    await waitFor(() => mounted.host.querySelector("[inert]") === null, "the card to arm");

    const approve = Array.from(mounted.host.querySelectorAll("button")).find((b) =>
      b.textContent?.startsWith("Approve"),
    );
    expect(approve).toBeDefined();
    approve?.click();
    expect(answered).toEqual([["call-1", true]]);

    mounted.rerender(<Shell onScreen={true} approvals={[call]} answered={answered} />);
    await waitFor(() => !textOf(mounted.host.innerHTML).includes("search_pages"));
  });

  // The user is on another page, so a keypress there is not aimed at this call.
  it("does not answer the floating copy from the keyboard", async () => {
    const answered: Array<[string, boolean]> = [];
    const mounted = await mountForInteraction(
      <Shell onScreen={false} approvals={[call]} answered={answered} />,
      600,
    );
    unmount = mounted.unmount;
    expect(textOf(mounted.host.innerHTML)).toContain("search_pages");

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true }));
    expect(answered).toEqual([]);
  });

  it("drops a chat's card once it has nothing waiting", async () => {
    const mounted = await mountForInteraction(
      <Shell onScreen={false} approvals={[call]} answered={[]} />,
    );
    unmount = mounted.unmount;
    expect(textOf(mounted.host.innerHTML)).toContain("search_pages");

    mounted.rerender(<Shell onScreen={false} approvals={[]} answered={[]} />);
    await waitFor(() => mounted.host.innerHTML === "");
  });

  it("shows heads-down approvals and opens the oldest for review", async () => {
    pending = [
      headsDownItem({ id: "att-2", seq: 2, sessionKey: "heads-down:q-2", body: "Newer" }),
      headsDownItem({ body: "Older" }),
      // A heads-down question is not an approval.
      headsDownItem({ id: "att-3", seq: 3, sessionKey: "heads-down:q-3", kind: "info" }),
    ];
    const opened: AttentionItem[] = [];
    const mounted = await mountForInteraction(
      <Shell onScreen={true} approvals={[]} answered={[]} opened={opened} />,
    );
    unmount = mounted.unmount;
    await waitFor(() => textOf(mounted.host.innerHTML).includes("Heads down needs your approval"));
    const text = textOf(mounted.host.innerHTML);
    expect(text).toContain("Older");
    expect(text).toContain("+1 waiting");

    Array.from(mounted.host.querySelectorAll("button"))
      .find((b) => b.textContent === "Review")
      ?.click();
    expect(opened.map((i) => i.id)).toEqual(["att-1"]);
  });

  it("leaves heads-down approvals to the Heads down page while it is open", async () => {
    pending = [headsDownItem()];
    const mounted = await mountForInteraction(
      <>
        <div id="elsewhere">
          <FloatingApprovals onOpenHeadsDown={() => {}} />
        </div>
        <div id="heads-down-page">
          <FloatingApprovals hideHeadsDown onOpenHeadsDown={() => {}} />
        </div>
      </>,
    );
    unmount = mounted.unmount;
    // Once the copy on another page shows it, the store has the item.
    await waitFor(() =>
      textOf(mounted.host.querySelector("#elsewhere")?.innerHTML ?? "").includes("Heads down"),
    );
    expect(mounted.host.querySelector("#heads-down-page")?.innerHTML).toBe("");
  });

  it("takes a chat's card away when the chat unmounts", async () => {
    const mounted = await mountForInteraction(
      <Shell onScreen={false} approvals={[call]} answered={[]} />,
    );
    unmount = mounted.unmount;
    expect(textOf(mounted.host.innerHTML)).toContain("search_pages");

    mounted.rerender(<FloatingApprovals onOpenHeadsDown={() => {}} />);
    await waitFor(() => mounted.host.innerHTML === "");
  });
});
