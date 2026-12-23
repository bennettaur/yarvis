import { afterAll, afterEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { createRoot } from "react-dom/client";
import type { AttentionItem } from "../../lib/attention";
import type { AgentQuestion, QuestionAnswer } from "../../lib/questions";
import * as questions from "../../lib/questions";
import { mountForInteraction, waitFor } from "../../test/render";
import QuestionDialog from "./QuestionDialog";

const QUESTION: AgentQuestion = {
  id: "q1",
  sessionKey: "ws-claude:w1",
  workspaceId: "w1",
  context: {
    task: "Adding rate limiting to the public API",
    reason: "The choice changes the config shape",
  },
  questions: [
    {
      question: "Which limiter should the API use?",
      header: "Limiter",
      options: [
        { label: "Token bucket", description: "Allows short bursts" },
        { label: "Fixed window" },
      ],
    },
    { question: "Anything else I should know?" },
  ],
  status: "pending",
  createdAt: "2026-10-16T12:00:00.000Z",
};

const SECOND: AgentQuestion = {
  ...QUESTION,
  id: "q2",
  context: { task: "Writing the migration" },
  questions: [{ question: "Should the old column be dropped?" }],
};

/** What the mocked server has waiting; a reply removes the set it answers. */
let waiting: AgentQuestion[] = [];
let failNextSend: Error | null = null;
const answered: { id: string; answers: QuestionAnswer[] }[] = [];
const declined: string[] = [];

function settleSet(id: string) {
  if (failNextSend) {
    const error = failNextSend;
    failNextSend = null;
    throw error;
  }
  waiting = waiting.filter((q) => q.id !== id);
}

const spies = [
  spyOn(questions, "questionsForItem").mockImplementation(async () => waiting),
  spyOn(questions, "answerQuestion").mockImplementation(async (id, answers) => {
    settleSet(id);
    answered.push({ id, answers });
  }),
  spyOn(questions, "declineQuestion").mockImplementation(async (id) => {
    settleSet(id);
    declined.push(id);
  }),
];

afterAll(() => {
  for (const spy of spies) spy.mockRestore();
});

const ITEM: AttentionItem = {
  id: "a1",
  seq: 1,
  source: "system",
  sessionKey: "ws-claude:w1",
  workspaceId: "w1",
  kind: "question",
  category: "general",
  title: "Fix the API",
  body: "Which limiter should the API use?",
  status: "pending",
  navTarget: { type: "workspace-claude", workspaceId: "w1" },
  createdAt: "2026-10-16T12:00:00.000Z",
  updatedAt: "2026-10-16T12:00:00.000Z",
};

const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

let unmount: (() => void) | null = null;
let closed = 0;

afterEach(() => {
  unmount?.();
  unmount = null;
  failNextSend = null;
  answered.length = 0;
  declined.length = 0;
  closed = 0;
});

async function mountDialog(sets: AgentQuestion[] = [QUESTION]): Promise<HTMLElement> {
  waiting = [...sets];
  const mounted = await mountForInteraction(
    createElement(QuestionDialog, {
      item: ITEM,
      onClose: () => {
        closed++;
      },
      onOpenSession: () => {},
    }),
  );
  unmount = mounted.unmount;
  return mounted.host;
}

function button(host: HTMLElement, label: string): HTMLButtonElement {
  const found = [...host.querySelectorAll("button")].find((b) => b.textContent?.includes(label));
  if (!found) throw new Error(`no button "${label}"`);
  return found;
}

/** Sets a textarea's value the way React's change tracking notices. */
function type(textarea: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set;
  setter?.call(textarea, value);
  textarea.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("QuestionDialog", () => {
  it("shows the workspace, the agent's task and reason, and each question", async () => {
    const text = (await mountDialog()).textContent ?? "";
    expect(text).toContain("Fix the API");
    expect(text).toContain("Adding rate limiting to the public API");
    expect(text).toContain("The choice changes the config shape");
    expect(text).toContain("Which limiter should the API use?");
    expect(text).toContain("Allows short bursts");
    expect(text).toContain("Anything else I should know?");
  });

  it("sends the picked option and typed text once every question has an answer", async () => {
    const host = await mountDialog();
    const send = button(host, "Send answers");
    expect(send.disabled).toBe(true);

    button(host, "Token bucket").click();
    await settle();
    expect(send.disabled).toBe(true);

    const free = host.querySelector<HTMLTextAreaElement>('textarea[aria-label="Answer 2"]');
    type(free!, "Keep it per-user");
    await settle();
    expect(send.disabled).toBe(false);

    send.click();
    await settle();
    expect(answered).toEqual([
      {
        id: "q1",
        answers: [{ selected: ["Token bucket"] }, { selected: [], text: "Keep it per-user" }],
      },
    ]);
    expect(closed).toBe(1);
  });

  it("declines when the user skips", async () => {
    const host = await mountDialog();
    button(host, "Skip").click();
    await settle();
    expect(declined).toEqual(["q1"]);
    expect(closed).toBe(1);
  });

  it("moves on to the session's next question, then closes after the last", async () => {
    const host = await mountDialog([QUESTION, SECOND]);
    expect(host.textContent).toContain("2 waiting");

    button(host, "Skip").click();
    await settle();
    expect(closed).toBe(0);
    expect(host.textContent).toContain("Should the old column be dropped?");
    expect(host.textContent).not.toContain("2 waiting");

    button(host, "Skip").click();
    await settle();
    expect(declined).toEqual(["q1", "q2"]);
    expect(closed).toBe(1);
  });

  it("reports finishing, not closing, once a reply leaves nothing waiting", async () => {
    let done = 0;
    waiting = [QUESTION];
    const mounted = await mountForInteraction(
      createElement(QuestionDialog, {
        item: ITEM,
        onClose: () => {
          closed++;
        },
        onDone: () => {
          done++;
        },
        onOpenSession: () => {},
      }),
    );
    unmount = mounted.unmount;
    button(mounted.host, "Skip").click();
    await settle();
    expect(done).toBe(1);
    expect(closed).toBe(0);
  });

  it("ignores clicks until armed when it opened without a click", async () => {
    waiting = [QUESTION];
    const mounted = await mountForInteraction(
      createElement(QuestionDialog, {
        item: ITEM,
        onClose: () => {
          closed++;
        },
        onOpenSession: () => {},
        armingMs: 300,
      }),
      50,
    );
    unmount = mounted.unmount;
    const skip = button(mounted.host, "Skip");
    expect(skip.parentElement?.hasAttribute("inert")).toBe(true);
    await settle();
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(skip.parentElement?.hasAttribute("inert")).toBe(false);
  });

  it("ignores Escape and close clicks until armed when it opened on its own", async () => {
    waiting = [QUESTION];
    const mounted = await mountForInteraction(
      createElement(QuestionDialog, {
        item: ITEM,
        onClose: () => {
          closed++;
        },
        onOpenSession: () => {},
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
    mounted.host.querySelector<HTMLButtonElement>('[aria-label="Close question"]')?.click();
    expect(closed).toBe(0);

    await waitFor(() => close()?.disabled === false, "arming");
    // The key listener is swapped in an effect, just after the buttons enable.
    await waitFor(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
      return closed > 0;
    }, "Escape to close it");
  });

  it("arms a question set again when the dialog reopens on it", async () => {
    waiting = [QUESTION];
    let item: AttentionItem | null = ITEM;
    const props = () => ({
      item,
      onClose: () => {
        closed++;
      },
      onOpenSession: () => {},
      armingMs: 300,
    });
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    unmount = () => {
      root.unmount();
      host.remove();
    };
    root.render(createElement(QuestionDialog, props()));
    await new Promise((resolve) => setTimeout(resolve, 450));
    expect(button(host, "Skip").parentElement?.hasAttribute("inert")).toBe(false);

    item = null;
    root.render(createElement(QuestionDialog, props()));
    await settle();
    item = { ...ITEM };
    root.render(createElement(QuestionDialog, props()));
    await settle();
    expect(button(host, "Skip").parentElement?.hasAttribute("inert")).toBe(true);
  });

  it("stays open with the error and keeps the user's draft when a send fails", async () => {
    const host = await mountDialog();
    button(host, "Token bucket").click();
    const free = host.querySelector<HTMLTextAreaElement>('textarea[aria-label="Answer 2"]');
    type(free!, "Keep it per-user");
    await settle();

    failNextSend = new Error("sidecar unreachable");
    button(host, "Send answers").click();
    await settle();

    expect(closed).toBe(0);
    expect(host.textContent).toContain("sidecar unreachable");
    expect(button(host, "Token bucket").getAttribute("aria-pressed")).toBe("true");
    expect(button(host, "Send answers").disabled).toBe(false);
  });
});
