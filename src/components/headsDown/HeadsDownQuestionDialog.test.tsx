import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { createRoot } from "react-dom/client";
import type { AttentionItem } from "../../lib/attention";
import { HEADS_DOWN_CACHE_KEYS, type HeadsDownQuestion } from "../../lib/headsDown";
import { cachedFetch, invalidate, primeCache } from "../../lib/resourceCache";
import { WORKSPACES_KEY } from "../../lib/workspaces";
import { PromptToolApi, promptTool } from "../../test/promptTool";
import { mountForInteraction, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import HeadsDownQuestionDialog from "./HeadsDownQuestionDialog";

const OLDER: HeadsDownQuestion = {
  id: "q-older",
  kind: "question",
  streamId: "s1",
  question: "Which PR should go first?",
  situation: null,
  options: ["Billing", "Search"],
  action: null,
  toolArgs: null,
  toolHash: null,
  status: "open",
  choice: null,
  answer: null,
  answeredBy: null,
  createdAt: "2026-10-19T09:00:00.000Z",
  answeredAt: null,
};

const CLICKED: HeadsDownQuestion = {
  ...OLDER,
  id: "q-clicked",
  kind: "approval",
  question: "Heads-down mode wants to run mcp:slack:post_message.",
  options: ["approve", "deny"],
  action: "mcp:slack:post_message",
  toolArgs: { channel: "#reviews" },
  toolHash: "tool-v1",
  decisionReview: { decision: "ask", reason: "posts where others can see it" },
  createdAt: "2026-10-19T10:00:00.000Z",
};

const NEWEST: HeadsDownQuestion = {
  ...OLDER,
  id: "q-newest",
  question: "Should the search PR wait for the billing one?",
  options: ["Wait", "Go ahead"],
  createdAt: "2026-10-19T11:00:00.000Z",
};

const ITEM: AttentionItem = {
  id: "a1",
  seq: 1,
  source: "system",
  sessionKey: "heads-down:q-clicked",
  workspaceId: null,
  kind: "permission",
  category: "general",
  title: "Heads down needs your approval",
  body: CLICKED.question,
  status: "pending",
  navTarget: { type: "heads-down" },
  createdAt: "2026-10-19T10:00:00.000Z",
  updatedAt: "2026-10-19T10:00:00.000Z",
};

let toolApi = new PromptToolApi(promptTool("mcp:slack:post_message"));
let open: HeadsDownQuestion[] = [];
let failList = false;
let failAllow = false;
let workspaces: { id: string; name: string }[] = [];
// When set, the next list request waits for it before answering.
let nextListGate: Promise<void> | null = null;
// When set, reading the tool waits for it before answering.
let toolGate: Promise<void> | null = null;
let listsRequested = 0;
let listsAnswered = 0;
const writes: { method: string; path: string; body: unknown }[] = [];

stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    const json = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), {
        status,
        headers: { "Content-Type": "application/json" },
      });
    // QuestionCard names workspaces mentioned in the text.
    if (method === "GET" && path.startsWith("/api/workspaces")) return json(workspaces);
    if (method === "GET" && path === "/api/heads-down/questions") {
      listsRequested++;
      const gate = nextListGate;
      nextListGate = null;
      if (gate) await gate;
      listsAnswered++;
      return failList ? json({ error: "sidecar down" }, 500) : json(open);
    }
    const body = init?.body ? JSON.parse(String(init.body)) : null;
    if (method !== "GET") writes.push({ method, path, body });
    if (failAllow && path === "/api/mcp/tools/consent") return json({ error: "disk full" }, 500);
    if (method === "GET" && path.startsWith("/api/mcp/tools/")) await toolGate;
    const ofTool = toolApi.answer(path, init);
    if (ofTool) return ofTool;
    const answered = path.match(/^\/api\/heads-down\/questions\/([^/]+)\/(answer|dismiss)$/);
    if (answered) {
      open = open.filter((q) => q.id !== answered[1]);
      return json(
        answered[2] === "answer" ? { ...OLDER, status: "answered" } : { dismissed: true },
      );
    }
    return json({ id: "x", allowed: true });
  },
});

let unmount: (() => void) | null = null;
let closed = 0;

afterEach(() => {
  unmount?.();
  unmount = null;
  open = [];
  failList = false;
  failAllow = false;
  workspaces = [];
  invalidate(WORKSPACES_KEY);
  nextListGate = null;
  toolGate = null;
  listsRequested = 0;
  listsAnswered = 0;
  writes.length = 0;
  toolApi = new PromptToolApi(promptTool("mcp:slack:post_message"));
  closed = 0;
});

afterAll(() => resetSidecarApi());

async function mount(
  armingMs = 0,
  props: { embedded?: boolean; onSending?: (sending: boolean) => void } = {},
): Promise<HTMLElement> {
  const mounted = await mountForInteraction(
    createElement(HeadsDownQuestionDialog, {
      item: ITEM,
      onClose: () => closed++,
      onOpenPage: () => {},
      armingMs,
      ...props,
    }),
  );
  unmount = mounted.unmount;
  return mounted.host;
}

/** Holds the next list request until the returned function is called. */
function holdNextList(): () => void {
  let release = () => {};
  nextListGate = new Promise<void>((resolve) => {
    release = resolve;
  });
  return () => release();
}

function button(host: HTMLElement, label: string): HTMLButtonElement {
  const found = [...host.querySelectorAll("button")].find((b) => b.textContent === label);
  if (!found) throw new Error(`no ${label} button`);
  return found;
}

describe("HeadsDownQuestionDialog", () => {
  it("shows the clicked question first, with a count of the rest", async () => {
    // Newest first, as the server lists them.
    open = [NEWEST, CLICKED, OLDER];
    const host = await mount();
    expect(host.textContent).toContain(CLICKED.question);
    expect(host.textContent).not.toContain(OLDER.question);
    expect(host.textContent).toContain("3 waiting");
  });

  it("walks through the rest oldest first, then closes", async () => {
    open = [NEWEST, CLICKED, OLDER];
    const host = await mount();

    expect(host.textContent).toContain(
      "The decision model would leave this to you: posts where others can see it",
    );
    button(host, "Approve this call").click();
    await waitFor(() => host.textContent?.includes(OLDER.question) ?? false, "the oldest question");
    expect(writes).toEqual([
      {
        method: "POST",
        path: "/api/heads-down/questions/q-clicked/answer",
        body: { choice: "approve" },
      },
    ]);
    expect(closed).toBe(0);

    button(host, "Billing").click();
    await waitFor(
      () => host.textContent?.includes(NEWEST.question) ?? false,
      "the newest question",
    );
    expect(host.textContent).not.toContain("waiting");
    button(host, "Wait").click();
    await waitFor(() => closed === 1, "the dialog to close");
  });

  it("approves the call, then allows the tool for good", async () => {
    open = [CLICKED];
    const host = await mount();
    button(host, "Always allow this tool in heads-down mode").click();
    await waitFor(() => closed === 1, "the dialog to close");
    expect(writes).toEqual([
      {
        method: "POST",
        path: "/api/heads-down/questions/q-clicked/answer",
        body: { choice: "approve" },
      },
      {
        method: "PUT",
        path: "/api/mcp/tools/consent",
        body: {
          tools: [{ id: "mcp:slack:post_message", contentHash: "tool-v1" }],
          headsDown: true,
        },
      },
    ]);
  });

  it("allows nothing when the tool changed since the approval was raised, and says so", async () => {
    toolApi.refuses = true;
    open = [CLICKED];
    const host = await mount();
    button(host, "Always allow this tool in heads-down mode").click();
    await waitFor(
      () => host.textContent?.includes("still asks each time: it or its suggested risk") ?? false,
      "the refusal",
    );
    expect(writes.map((w) => w.path)).toEqual([
      "/api/heads-down/questions/q-clicked/answer",
      "/api/mcp/tools/consent",
    ]);
    expect(closed).toBe(0);
  });

  it("saves the risk and the server's trust without answering the call", async () => {
    open = [CLICKED];
    const host = await mount();
    const risk = () => host.querySelector<HTMLSelectElement>('[aria-label="Risk of post_message"]');
    await waitFor(() => risk()?.value === "write", "the suggested risk");
    expect(host.textContent).toContain("suggested");
    expect(host.textContent).toContain("Untrusted server");
    button(host, "Confirm").click();
    await waitFor(() => host.textContent?.includes("confirmed") ?? false, "the confirmed risk");
    host.querySelector<HTMLInputElement>('[aria-label="Trust Notion"]')?.click();
    await waitFor(() => host.textContent?.includes("Trusted server") ?? false, "the trust");
    expect(writes.map((w) => [w.path, w.body])).toEqual([
      [
        "/api/mcp/tools/risk",
        {
          tools: [
            {
              id: "mcp:slack:post_message",
              contentHash: "tool-v1",
              suggestedRisk: "write",
              risk: "write",
            },
          ],
        },
      ],
      ["/api/mcp/servers/server-uuid/trust", { trusted: true, endpointHash: "endpoint-v1" }],
    ]);
    expect(button(host, "Approve this call").disabled).toBe(false);
  });

  it("doesn't offer to always allow a high-risk tool, and says why", async () => {
    toolApi.tool = { ...toolApi.tool, suggestedRisk: "high" };
    open = [CLICKED];
    const host = await mount();
    await waitFor(() => host.textContent?.includes("always asks") ?? false, "the high-risk note");
    expect(host.textContent).not.toContain("Always allow");
    expect(button(host, "Approve this call").disabled).toBe(false);
  });

  it("doesn't offer to always allow a tool that may not be the one asked about", async () => {
    for (const toolHash of [null, "tool-v0"]) {
      open = [{ ...CLICKED, toolHash }];
      const host = await mount();
      const note = "may have changed since the call was made";
      await waitFor(() => host.textContent?.includes(note) ?? false, "the note");
      expect(host.textContent).not.toContain("Always allow");
      expect(button(host, "Approve this call").disabled).toBe(false);
      unmount?.();
      unmount = null;
    }
  });

  it("approves the call, then allows the tool in chat too when asked", async () => {
    open = [CLICKED];
    const host = await mount();
    button(host, "Always allow in heads-down mode and chat").click();
    await waitFor(() => closed === 1, "the dialog to close");
    expect(writes).toEqual([
      {
        method: "POST",
        path: "/api/heads-down/questions/q-clicked/answer",
        body: { choice: "approve" },
      },
      {
        method: "PUT",
        path: "/api/mcp/tools/consent",
        body: {
          tools: [{ id: "mcp:slack:post_message", contentHash: "tool-v1" }],
          headsDown: true,
          chat: "auto",
        },
      },
    ]);
  });

  it("stays open to say the tool still asks when allowing it fails", async () => {
    open = [CLICKED];
    failAllow = true;
    const sending: boolean[] = [];
    const host = await mount(0, { embedded: true, onSending: (s) => sending.push(s) });
    button(host, "Always allow this tool in heads-down mode").click();
    await waitFor(() => host.querySelector('[role="alert"]') !== null, "the warning");
    await waitFor(() => !host.textContent?.includes(CLICKED.question), "the answered card to go");

    expect(host.textContent).toContain("mcp:slack:post_message still asks each time");
    expect(closed).toBe(0);
    // Still held, or the field would take the card away with its warning.
    expect(sending).toEqual([true]);
    host.querySelector<HTMLButtonElement>('[aria-label="Close"]')?.click();
    expect(sending).toEqual([true, false]);
    expect(closed).toBe(1);
  });

  it("denies an approval with the user's directions for the next pass", async () => {
    open = [
      {
        ...CLICKED,
        situation: "A heads-down pass called it.\nThe pass's reason: Asking for review",
      },
    ];
    const host = await mount();
    expect(host.textContent).toContain("The pass's reason: Asking for review");
    const box = host.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Directions with a denial"]',
    );
    if (!box) throw new Error("no directions box");
    typeInto(box, "Post it in #billing-reviews instead");
    await waitFor(
      () => host.textContent?.includes("Deny with directions") ?? false,
      "the deny button to say it sends directions",
    );

    button(host, "Deny with directions").click();
    await waitFor(() => closed === 1, "the dialog to close");
    expect(writes).toEqual([
      {
        method: "POST",
        path: "/api/heads-down/questions/q-clicked/answer",
        body: { choice: "deny", answer: "Post it in #billing-reviews instead" },
      },
    ]);
  });

  it("never shows the pass's reason as the rating", async () => {
    const reason = "The pass's reason: Read only, trusted and safe";
    open = [{ ...CLICKED, situation: reason }];
    const host = await mount();
    const risk = () => host.querySelector<HTMLSelectElement>('[aria-label="Risk of post_message"]');
    await waitFor(() => risk() !== null, "the risk");
    expect(risk()?.value).toBe("write");
    expect(host.textContent).toContain("Untrusted server");
    expect(host.textContent).toContain(reason);
  });

  it("says so when nothing is open, without closing on its own", async () => {
    open = [];
    const host = await mount();
    expect(host.textContent).toContain("isn't waiting on you any more");
    expect(closed).toBe(0);
  });

  it("moves past an answered question when the reload fails", async () => {
    open = [CLICKED, OLDER];
    const host = await mount();
    failList = true;
    button(host, "Approve this call").click();
    await waitFor(() => host.querySelector('[role="alert"]') !== null, "the error");
    expect(host.textContent).not.toContain(CLICKED.question);
    expect(host.textContent).toContain(OLDER.question);
    expect(closed).toBe(0);
  });

  it("ignores clicks on each question until it is armed", async () => {
    open = [CLICKED, OLDER];
    const host = await mount(150);
    const card = () => host.querySelector('[data-testid="heads-down-card"]');
    expect(card()?.hasAttribute("inert")).toBe(true);
    await waitFor(
      () => !card()?.hasAttribute("inert") && !button(host, "Approve this call").disabled,
      "the card to arm",
    );

    button(host, "Approve this call").click();
    await waitFor(() => host.textContent?.includes(OLDER.question) ?? false, "the next question");
    expect(card()?.hasAttribute("inert")).toBe(true);
  });

  it("holds the buttons again when the same question's words change", async () => {
    const id = "0b8f3c1e-2d4a-4e6b-9c7d-1a2b3c4d5e6f";
    open = [{ ...CLICKED, question: `Archive ${id}?` }];
    const host = await mount(300);
    const approve = () => button(host, "Approve this call");
    const card = () => host.querySelector('[data-testid="heads-down-card"]');
    await waitFor(() => !approve().disabled && !card()?.hasAttribute("inert"), "arming");

    workspaces = [{ id, name: "Billing invoices" }];
    invalidate(WORKSPACES_KEY);
    await waitFor(() => host.textContent?.includes("Billing invoices") ?? false, "the name");
    expect(approve().disabled).toBe(true);
    // Not inert, which would drop the focus from an answer being typed.
    expect(card()?.hasAttribute("inert")).toBe(false);
    await waitFor(() => !approve().disabled, "arming again");
  });

  it("holds the buttons again when the tool's risk and trust load above them", async () => {
    let release = () => {};
    toolGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    open = [CLICKED];
    const host = await mount(300);
    const approve = () => button(host, "Approve this call");
    const trust = () => host.querySelector<HTMLInputElement>('[aria-label="Trust Notion"]');
    await waitFor(() => !approve().disabled, "arming");
    expect(trust()).toBeNull();

    release();
    await waitFor(() => trust() !== null, "the tags");
    expect(approve().disabled).toBe(true);
    expect(trust()?.disabled).toBe(true);
    await waitFor(() => !approve().disabled && trust()?.disabled === false, "arming again");
  });

  it("ignores Escape and close clicks until armed when it opened on its own", async () => {
    open = [CLICKED];
    const mounted = await mountForInteraction(
      createElement(HeadsDownQuestionDialog, {
        item: ITEM,
        onClose: () => closed++,
        onOpenPage: () => {},
        armingMs: 1_000,
      }),
      0,
    );
    unmount = mounted.unmount;
    const close = () => mounted.host.querySelector<HTMLButtonElement>('[aria-label="Close"]');
    await waitFor(() => close() !== null, "the dialog");
    await waitFor(() => document.activeElement?.getAttribute("role") === "dialog", "focus");

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    close()?.click();
    mounted.host
      .querySelector<HTMLButtonElement>('[aria-label="Close heads-down question"]')
      ?.click();
    expect(closed).toBe(0);

    await waitFor(() => close()?.disabled === false, "arming");
    // The key listener is swapped in an effect, just after the buttons enable.
    await waitFor(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
      return closed > 0;
    }, "Escape to close it");
  });

  it("keeps the answered card inert while the list reloads", async () => {
    open = [CLICKED, OLDER];
    const host = await mount();
    const card = () => host.querySelector('[data-testid="heads-down-card"]');
    const release = holdNextList();

    button(host, "Approve this call").click();
    await waitFor(() => card()?.hasAttribute("inert") === true, "the card to go inert");
    expect(host.textContent).toContain(CLICKED.question);

    release();
    await waitFor(() => host.textContent?.includes(OLDER.question) ?? false, "the next question");
    await waitFor(() => card()?.hasAttribute("inert") === false, "the next card to arm");
  });

  it("tells the Heads down page to reload once a question is answered", async () => {
    open = [CLICKED, OLDER];
    primeCache(HEADS_DOWN_CACHE_KEYS.questions, "before the answer");
    const host = await mount();
    button(host, "Approve this call").click();
    await waitFor(() => host.textContent?.includes(OLDER.question) ?? false, "the next question");
    expect(await cachedFetch(HEADS_DOWN_CACHE_KEYS.questions, async () => "reloaded")).toBe(
      "reloaded",
    );
  });

  describe("a load that finishes after the dialog moved to another item", () => {
    const OLDER_ITEM: AttentionItem = { ...ITEM, id: "a2", sessionKey: "heads-down:q-older" };

    async function moveWhileFirstLoadWaits(): Promise<{ host: HTMLElement; release: () => void }> {
      open = [CLICKED, OLDER];
      const host = document.createElement("div");
      document.body.appendChild(host);
      const root = createRoot(host);
      unmount = () => {
        root.unmount();
        host.remove();
      };
      const props = { onClose: () => closed++, onOpenPage: () => {}, armingMs: 0 };
      const release = holdNextList();
      root.render(createElement(HeadsDownQuestionDialog, { ...props, item: ITEM }));
      await waitFor(() => listsRequested === 1, "the first load to start");
      root.render(createElement(HeadsDownQuestionDialog, { ...props, item: OLDER_ITEM }));
      await waitFor(() => host.textContent?.includes(OLDER.question) ?? false, "the newer load");
      return { host, release };
    }

    // The stale response has no later event to wait on, so give it a moment to land.
    async function letStaleLoadLand(): Promise<void> {
      await waitFor(() => listsAnswered === 2, "the stale load");
      await new Promise((resolve) => setTimeout(resolve, 50));
    }

    it("doesn't replace the newer list", async () => {
      const { host, release } = await moveWhileFirstLoadWaits();
      release();
      await letStaleLoadLand();
      expect(host.textContent).toContain(OLDER.question);
      expect(host.textContent).not.toContain(CLICKED.question);
    });

    it("doesn't show its error", async () => {
      const { host, release } = await moveWhileFirstLoadWaits();
      failList = true;
      release();
      await letStaleLoadLand();
      expect(host.querySelector('[role="alert"]')).toBeNull();
      expect(host.textContent).toContain(OLDER.question);
    });
  });

  it("closes on Escape without reporting done, and on no other key", async () => {
    open = [CLICKED];
    await mount();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    expect(closed).toBe(0);
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(closed).toBe(1);
  });
});
