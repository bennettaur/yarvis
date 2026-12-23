import { afterAll, afterEach, beforeAll, describe, expect, it } from "bun:test";
import type { AttentionItem, PermissionRequest } from "../../lib/attention";
import type { PendingApproval } from "../../lib/chat";
import type { HeadsDownQuestion } from "../../lib/headsDown";
import { setOffscreenChat } from "../../lib/offscreenApprovals";
import type { AgentQuestion } from "../../lib/questions";
import { mountForInteraction, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import AgentFieldPanel from "./AgentFieldPanel";
import FieldPrompts, { isFieldPrompt } from "./FieldPrompts";

let pending: AttentionItem[] = [];
let permissions: PermissionRequest[] = [];
let questions: AgentQuestion[] = [];
let headsDown: HeadsDownQuestion[] = [];
let push: (item: AttentionItem) => void = () => {};
let answerStatus = 200;
const writes: { path: string; body: unknown }[] = [];

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if ((init?.method ?? "GET") !== "GET") {
      writes.push({ path, body: init?.body ? JSON.parse(String(init.body)) : null });
      if (path.startsWith("/api/attention/permissions/")) permissions = [];
      return json({}, answerStatus);
    }
    if (path.startsWith("/api/attention/permissions")) return json(permissions);
    if (path.startsWith("/api/attention")) return json(pending);
    if (path.startsWith("/api/questions")) return json(questions);
    if (path === "/api/heads-down/questions") return json(headsDown);
    return json([]);
  },
  streamSSE: async function* (_path: string, init: RequestInit = {}) {
    const queue: AttentionItem[] = [];
    let wake = () => {};
    push = (item) => {
      queue.push(item);
      wake();
    };
    init.signal?.addEventListener("abort", () => wake());
    while (!init.signal?.aborted) {
      const item = queue.shift();
      if (item) yield JSON.stringify({ type: "item", item });
      else
        await new Promise<void>((resolve) => {
          wake = resolve;
        });
    }
  },
});

const item = (overrides: Partial<AttentionItem> = {}): AttentionItem => ({
  id: "perm",
  seq: 1,
  source: "claude-hook",
  sessionKey: "ws:w1/t1/p1",
  workspaceId: "w1",
  kind: "permission",
  category: "general",
  title: "Fix the API",
  body: null,
  status: "pending",
  navTarget: null,
  createdAt: "2026-12-01T00:00:00Z",
  updatedAt: "2026-12-01T00:00:00Z",
  ...overrides,
});
const QUESTION_ITEM = item({
  id: "ask",
  seq: 2,
  source: "chat-agent",
  sessionKey: "ws:w2/t1/p1",
  kind: "question",
  title: "Billing",
});
const headsDownItem = (id: string, seq: number, payload?: unknown) =>
  item({
    id: `hd-${id}`,
    seq,
    source: "system",
    sessionKey: `heads-down:${id}`,
    workspaceId: null,
    title: "Heads down needs your approval",
    payload,
  });

const REQUEST: PermissionRequest = {
  id: "req-1",
  sessionKey: "ws:w1/t1/p1",
  workspaceId: "w1",
  workspaceName: "Fix the API",
  toolName: "Bash",
  toolInput: { command: "rm -rf build", dangerouslyDisableSandbox: true },
  cwd: "/Users/me/ws/fix-the-api",
  permissionMode: "default",
  lastReply: "The build folder is stale.",
  lastPrompt: "rebuild it",
  purpose: null,
  createdAt: "2026-12-01T00:00:00Z",
};
const QUESTION: AgentQuestion = {
  id: "q-1",
  sessionKey: "ws:w2/t1/p1",
  workspaceId: "w2",
  context: { task: "Billing migration", reason: "Two ways to do it" },
  questions: [{ question: "Which table first?", options: [{ label: "Invoices" }] }],
  status: "pending",
  createdAt: "2026-12-01T00:00:00Z",
};
const headsDownQuestion = (id: string): HeadsDownQuestion => ({
  id,
  kind: "approval",
  streamId: null,
  question: `Run ${id}?`,
  situation: null,
  options: ["approve", "deny"],
  action: "mcp:slack:post_message",
  toolArgs: { channel: `#${id}` },
  status: "open",
  choice: null,
  answer: null,
  answeredBy: null,
  createdAt: "2026-12-01T00:00:00Z",
  answeredAt: null,
});
const CALL: PendingApproval = {
  id: "call-1",
  toolId: "mcp:server:search_pages",
  reason: "To find the roadmap",
  name: "search_pages",
  server: "Notion",
  args: { query: "roadmap" },
};

// happy-dom lays nothing out, so the field needs a size to place prompts in.
let fieldSize = { width: 1400, height: 900 };
const original = {
  width: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth"),
  height: Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight"),
};
beforeAll(() => {
  Object.defineProperty(HTMLElement.prototype, "clientWidth", {
    configurable: true,
    get: () => fieldSize.width,
  });
  Object.defineProperty(HTMLElement.prototype, "clientHeight", {
    configurable: true,
    get: () => fieldSize.height,
  });
});

let unmount: (() => void) | null = null;
afterEach(() => {
  unmount?.();
  unmount = null;
  setOffscreenChat("omni", null);
  fieldSize = { width: 1400, height: 900 };
  pending = [];
  permissions = [];
  questions = [];
  headsDown = [];
  answerStatus = 200;
  writes.length = 0;
});
afterAll(() => {
  const restore = (name: "clientWidth" | "clientHeight", descriptor?: PropertyDescriptor) => {
    if (descriptor) Object.defineProperty(HTMLElement.prototype, name, descriptor);
    else Reflect.deleteProperty(HTMLElement.prototype, name);
  };
  restore("clientWidth", original.width);
  restore("clientHeight", original.height);
  resetSidecarApi();
});

const field = (props: Partial<Parameters<typeof FieldPrompts>[0]> = {}) => (
  <AgentFieldPanel
    subscribe={() => () => {}}
    prompts={
      <FieldPrompts
        openInDialog={null}
        covered={false}
        onOpenQuestionSession={() => {}}
        onOpenPermissionSession={() => {}}
        onOpenHeadsDown={() => {}}
        armingMs={20}
        {...props}
      />
    }
  />
);

async function mount(props: Parameters<typeof field>[0] = {}) {
  const mounted = await mountForInteraction(field(props), 0);
  unmount = mounted.unmount;
  return mounted;
}

const cards = (host: HTMLElement) => [
  ...host.querySelectorAll<HTMLElement>(".agent-field-prompt:not([hidden])"),
];
const cardWith = (host: HTMLElement, text: string) =>
  cards(host).find((card) => card.textContent?.includes(text));
const button = (within: HTMLElement | undefined, label: string) =>
  [...(within?.querySelectorAll("button") ?? [])].find(
    (b) => b.textContent?.trim() === label || b.getAttribute("aria-label") === label,
  );
const isArmed = (el: Element | undefined) => el !== undefined && el.closest("[inert]") === null;

describe("FieldPrompts", () => {
  it("shows each prompt once, with everything its dialog shows", async () => {
    pending = [headsDownItem("two", 4), headsDownItem("one", 3), QUESTION_ITEM, item()];
    permissions = [REQUEST];
    questions = [QUESTION];
    headsDown = [headsDownQuestion("one"), headsDownQuestion("two")];
    setOffscreenChat("omni", {
      key: "omni",
      label: "Omni Chat",
      approvals: [CALL],
      respond: () => {},
    });
    fieldSize = { width: 2200, height: 1400 };
    const { host } = await mount();
    await waitFor(() => cardWith(host, "#two") !== undefined, "the last heads-down card");
    await waitFor(() => cardWith(host, "Which table first?") !== undefined, "the question");
    await waitFor(() => cardWith(host, "rm -rf build") !== undefined, "the permission prompt");
    expect(cards(host)).toHaveLength(5);

    const permission = cardWith(host, "rm -rf build")?.textContent;
    for (const fact of [
      "Runs outside the sandbox",
      "dangerouslyDisableSandbox",
      "/Users/me/ws/fix-the-api",
      "The build folder is stale.",
      "rebuild it",
    ]) {
      expect(permission).toContain(fact);
    }
    expect(cardWith(host, "Which table first?")?.textContent).toContain("Two ways to do it");
    // Each heads-down card holds only its own question.
    expect(cardWith(host, "#one")?.textContent).not.toContain("#two");
    const chat = cardWith(host, "Omni Chat")?.textContent;
    expect(chat).toContain("search_pages");
    expect(chat).toContain("To find the roadmap");
    expect(chat).toContain('"roadmap"');
  });

  it("ignores clicks at first, then approves and takes the card away", async () => {
    pending = [item()];
    permissions = [REQUEST];
    const { host } = await mount({ armingMs: 150 });
    await waitFor(() => button(cards(host)[0], "Approve") !== undefined, "the prompt");
    expect(isArmed(button(cards(host)[0], "Approve"))).toBe(false);
    await waitFor(
      () => isArmed(cards(host)[0]) && button(cards(host)[0], "Approve")?.disabled === false,
      "the prompt to accept clicks",
    );
    button(cards(host)[0], "Approve")?.click();
    await waitFor(() => cards(host).length === 0, "the card to go");
    expect(writes).toContainEqual({
      path: "/api/attention/permissions/req-1",
      body: { behavior: "allow" },
    });
  });

  it("says so when an answer came too late, rather than vanishing", async () => {
    pending = [item()];
    permissions = [REQUEST];
    const { host } = await mount();
    await waitFor(
      () => isArmed(cards(host)[0]) && button(cards(host)[0], "Approve")?.disabled === false,
      "the prompt to accept clicks",
    );
    answerStatus = 410;
    button(cards(host)[0], "Approve")?.click();
    await waitFor(
      () => cards(host)[0]?.textContent?.includes("already answered or timed out") === true,
      "the error",
    );
  });

  it("leaves out an item with nothing left to answer", async () => {
    pending = [item(), QUESTION_ITEM];
    questions = [QUESTION];
    const { host } = await mount();
    await waitFor(
      () => cards(host).length === 1 && cardWith(host, "Which table first?") !== undefined,
      "only the question",
    );
  });

  it("hides a card until its session asks again", async () => {
    pending = [QUESTION_ITEM];
    questions = [QUESTION];
    const { host } = await mount();
    await waitFor(() => isArmed(button(cards(host)[0], "Close")), "the card to accept clicks");
    button(cards(host)[0], "Close")?.click();
    await waitFor(() => cards(host).length === 0, "the card to go");
    push({ ...QUESTION_ITEM, updatedAt: "2026-12-01T00:05:00Z" });
    await waitFor(() => cards(host).length === 1, "the card to come back");
    expect(writes).toHaveLength(0);
  });

  it("keeps a typed answer when the item is raised again", async () => {
    pending = [QUESTION_ITEM];
    questions = [QUESTION];
    headsDown = [headsDownQuestion("one")];
    const { host } = await mount();
    const note = () => host.querySelector("textarea");
    await waitFor(() => note() !== null, "the note field");
    typeInto(note() as HTMLTextAreaElement, "after lunch");
    push({ ...QUESTION_ITEM, title: "Billing again", updatedAt: "2026-12-01T00:05:00Z" });
    push(headsDownItem("one", 9));
    await waitFor(() => cards(host).length === 2, "the later item");
    expect(note()?.value).toBe("after lunch");
  });

  it("keeps the field's keys out of a card, and hands focus back when it goes", async () => {
    pending = [QUESTION_ITEM];
    questions = [QUESTION];
    const { host } = await mount();
    await waitFor(() => isArmed(button(cards(host)[0], "Invoices")), "the card to accept clicks");
    const option = button(cards(host)[0], "Invoices") as HTMLButtonElement;
    option.focus();
    const press = (key: string) =>
      document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
    press("h");
    const start = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("jack in"),
    );
    expect(start?.hidden).toBe(false);

    press("Escape");
    await waitFor(() => cards(host).length === 0, "Escape to hide the card");
    press("h");
    expect(start?.hidden).toBe(true);
  });

  it("closes only the card the keyboard is in", async () => {
    pending = [QUESTION_ITEM, item()];
    permissions = [REQUEST];
    questions = [QUESTION];
    const { host } = await mount();
    await waitFor(() => isArmed(button(cardWith(host, "Invoices"), "Invoices")), "the question");
    button(cardWith(host, "Invoices"), "Invoices")?.focus();
    document.activeElement?.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
    );
    await waitFor(() => cardWith(host, "Invoices") === undefined, "the question to go");
    expect(cardWith(host, "rm -rf build")).toBeDefined();
  });

  it("drops a card while its item is open in a dialog", async () => {
    pending = [headsDownItem("two", 4), headsDownItem("one", 3), QUESTION_ITEM];
    questions = [QUESTION];
    headsDown = [headsDownQuestion("one"), headsDownQuestion("two")];
    const { host, rerender } = await mount();
    await waitFor(() => cards(host).length === 3, "every card");
    rerender(field({ openInDialog: headsDownItem("one", 3), covered: true }));
    await waitFor(() => cards(host).length === 1, "both heads-down cards to go");
    expect(cardWith(host, "Which table first?")).toBeDefined();
    expect(isArmed(cards(host)[0])).toBe(false);
  });

  it("counts the prompts there is no room for", async () => {
    pending = [headsDownItem("two", 4), headsDownItem("one", 3)];
    headsDown = [headsDownQuestion("one"), headsDownQuestion("two")];
    fieldSize = { width: 500, height: 500 };
    const { host } = await mount();
    await waitFor(() => cardWith(host, "#one") !== undefined, "the oldest prompt");
    expect(cards(host)).toHaveLength(1);
    expect(host.textContent).toContain("+1 more waiting on you");
  });
});

describe("isFieldPrompt", () => {
  it("leaves a held merge to its own pop-up", () => {
    const review = { headsDownMergeReview: { questionId: "one", prs: [] } };
    expect(isFieldPrompt(headsDownItem("one", 1))).toBe(true);
    expect(isFieldPrompt(headsDownItem("one", 1, review))).toBe(false);
    expect(isFieldPrompt(item({ kind: "completed" }))).toBe(false);
  });
});
