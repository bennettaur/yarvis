import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { AttentionItem, AttentionNavTarget } from "../../lib/attention";
import { mountForInteraction, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";

const MERGE: AttentionItem = {
  id: "a1",
  seq: 2,
  source: "system",
  sessionKey: "heads-down-merge:acme/infra#7",
  workspaceId: null,
  kind: "info",
  category: "general",
  title: "Heads down is merging acme/infra#7",
  body: "Bump the load balancer timeout",
  status: "pending",
  navTarget: { type: "pr", owner: "acme", repo: "infra", number: 7 },
  payload: {
    headsDownMerge: {
      repo: "acme/infra",
      number: 7,
      title: "Bump the load balancer timeout",
      risk: "high",
      why: "You approved it when I asked.",
    },
  },
  createdAt: "2026-10-22T15:00:00Z",
  updatedAt: "2026-10-22T15:00:00Z",
};

/** An older merge the backstop raised, for a call that didn't name its repo. */
const UNANNOUNCED: AttentionItem = {
  ...MERGE,
  id: "a3",
  seq: 1,
  sessionKey: "heads-down-merge:#9",
  title: "Heads down is merging #9",
  body: null,
  navTarget: { type: "heads-down" },
  payload: { headsDownMerge: { repo: "", number: 9, risk: "unknown", why: "Merged unannounced." } },
};

/** An instruction that mentions merging, sent to a session without announcing a merge. */
const INSTRUCTION: AttentionItem = {
  ...MERGE,
  id: "a5",
  sessionKey: "heads-down-merge:workspace:w1:ab12",
  title: "Heads down is sending an instruction that mentions merging",
  body: null,
  navTarget: { type: "workspace", workspaceId: "w1" },
  payload: {
    headsDownMerge: {
      repo: "",
      number: null,
      workspaceId: "w1",
      risk: "unknown",
      why: "It is sending this to the workspace's session:\n\nAudit the comments. Don't merge PR #12",
    },
  },
};

/** An ordinary bell item, which mustn't pop up. */
const OTHER: AttentionItem = {
  ...MERGE,
  id: "a2",
  seq: 1,
  sessionKey: "heads-down:q1",
  title: "Heads down has a question",
  payload: null,
};

/** A merge held back for open review feedback, waiting on the user's answer. */
const HELD: AttentionItem = {
  ...MERGE,
  id: "a4",
  seq: 3,
  sessionKey: "heads-down:q9",
  kind: "permission",
  title: "Heads down needs your approval",
  body: "Merge acme/billing#12? It has open review feedback.",
  navTarget: { type: "heads-down" },
  payload: {
    headsDownMergeReview: {
      questionId: "q9",
      unchecked: null,
      decisionReview: { decision: "ask", reason: "merging can't be undone" },
      prs: [
        {
          repo: "acme/billing",
          number: 12,
          title: "Bill monthly",
          workspaceId: "w1",
          handedOff: true,
          threads: [
            {
              path: "src/billing.ts",
              line: 10,
              outdated: false,
              author: "sam",
              body: "This drops the retry.",
              replies: 1,
            },
          ],
          threadCount: 1,
          threadsTruncated: false,
          changesRequestedBy: ["sam"],
          fromOutsiders: false,
        },
      ],
    },
  },
};

type HeldPr = Record<string, unknown>;

/** HELD with its one PR changed, or a review payload of its own. */
function held(id: string, pr: HeldPr, review: HeldPr = {}): AttentionItem {
  const base = (HELD.payload as { headsDownMergeReview: { prs: HeldPr[] } }).headsDownMergeReview;
  return {
    ...HELD,
    id,
    sessionKey: `heads-down:${id}`,
    payload: {
      headsDownMergeReview: {
        ...base,
        questionId: id,
        prs: [{ ...base.prs[0], ...pr }],
        ...review,
      },
    },
  };
}

let pending: AttentionItem[] = [];
const patches: { path: string; body: unknown }[] = [];
const posts: { path: string; body: unknown }[] = [];
let openQuestions: unknown[] = [];
/** Sends an item down the live stream, as when one is raised again. */
let pushItem: (item: AttentionItem) => void = () => {};
/** What answering a question returns. */
let answerResponse = () => new Response("{}", { headers: { "content-type": "application/json" } });

stubSidecarApi({
  // Held open until the store stops, so it doesn't loop on reconnects.
  streamSSE: (_path: string, init?: RequestInit) =>
    (async function* () {
      const signal = init?.signal;
      while (signal && !signal.aborted) {
        const item = await new Promise<AttentionItem | null>((resolve) => {
          pushItem = resolve;
          signal.addEventListener("abort", () => resolve(null), { once: true });
        });
        if (item) yield JSON.stringify({ type: "item", item });
      }
    })(),
  sidecarFetch: async (path: string, init?: RequestInit) => {
    const json = (body: unknown) =>
      new Response(JSON.stringify(body), { headers: { "content-type": "application/json" } });
    if (init?.method === "POST") {
      posts.push({ path, body: typeof init.body === "string" ? JSON.parse(init.body) : null });
      return answerResponse();
    }
    if (init?.method === "PATCH") {
      const body = typeof init.body === "string" ? JSON.parse(init.body) : null;
      patches.push({ path, body });
      const id = path.slice(path.lastIndexOf("/") + 1);
      const item = pending.find((p) => p.id === id) ?? MERGE;
      return json({ ...item, status: body?.status });
    }
    if (path.startsWith("/api/attention")) return json(pending);
    if (path === "/api/heads-down/questions" && openQuestions.length > 0) {
      return json(openQuestions);
    }
    return new Response("{}", { status: 404 });
  },
});

const MergeAlert = (await import("./MergeAlert")).default;

const mounted: (() => void)[] = [];
const opened: AttentionItem[] = [];
const navigated: AttentionNavTarget[] = [];

async function mount(armingMs = 0) {
  const view = await mountForInteraction(
    createElement(MergeAlert, {
      onOpen: (item: AttentionItem) => opened.push(item),
      onNavigate: (target: AttentionNavTarget) => navigated.push(target),
      armingMs,
    }),
  );
  mounted.push(view.unmount);
  return view.host;
}

afterEach(() => {
  for (const unmount of mounted.splice(0)) unmount();
  pending = [];
  openQuestions = [];
  patches.length = 0;
  posts.length = 0;
  opened.length = 0;
  navigated.length = 0;
  answerResponse = () => new Response("{}", { headers: { "content-type": "application/json" } });
});

function directionsBox(host: HTMLElement): HTMLTextAreaElement {
  const box = host.querySelector<HTMLTextAreaElement>(
    'textarea[aria-label="Directions with a denial"]',
  );
  if (!box) throw new Error("no directions box");
  return box;
}

describe("MergeAlert", () => {
  it("pops up a pending merge with its risk, and ignores other bell items", async () => {
    pending = [MERGE, OTHER];
    const host = await mount();

    const dialog = host.querySelector('[role="alertdialog"]');
    expect(dialog?.getAttribute("aria-label")).toBe("Heads down is merging acme/infra#7");
    expect(dialog?.textContent).toContain("Heads down is merging a PR");
    expect(dialog?.textContent).toContain("acme/infra#7");
    expect(dialog?.textContent).toContain("Heads down rates it high risk");
    expect(dialog?.textContent).toContain("PR title: Bump the load balancer timeout");
    expect(dialog?.textContent).toContain("You approved it when I asked.");
    expect(dialog?.textContent).not.toContain("more alert");
  });

  it("shows an instruction that mentions merging as one, with its text", async () => {
    pending = [INSTRUCTION];
    const host = await mount();

    const dialog = host.querySelector('[role="alertdialog"]');
    expect(dialog?.getAttribute("aria-label")).toBe(
      "Heads down is sending an instruction that mentions merging",
    );
    expect(dialog?.textContent).toContain(
      "Heads down is sending an instruction that mentions merging",
    );
    expect(dialog?.textContent).toContain("A workspace's session");
    expect(dialog?.textContent).toContain("Audit the comments. Don't merge PR #12");
    expect(dialog?.textContent).not.toContain("is merging");
  });

  it("clears the item when dismissed", async () => {
    pending = [MERGE];
    const host = await mount();

    [...host.querySelectorAll("button")].find((b) => b.textContent === "Got it")?.click();
    await new Promise((resolve) => setTimeout(resolve, 50));

    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
    expect(patches).toEqual([{ path: "/api/attention/a1", body: { status: "dismissed" } }]);
  });

  it("closes on Escape without letting the key reach a dialog underneath", async () => {
    pending = [MERGE];
    const host = await mount();
    let reachedBelow = false;
    const below = () => {
      reachedBelow = true;
    };
    window.addEventListener("keydown", below);

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await new Promise((resolve) => setTimeout(resolve, 50));
    window.removeEventListener("keydown", below);

    expect(reachedBelow).toBe(false);
    expect(patches).toEqual([{ path: "/api/attention/a1", body: { status: "dismissed" } }]);
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("ignores a key and a click that land before it arms", async () => {
    pending = [MERGE];
    const host = await mount(1_000);
    const button = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === "Got it");
    await waitFor(() => button() !== undefined, "the alert");
    // Focus is on the dialog, so Return has no button to press.
    expect(document.activeElement).toBe(host.querySelector('[role="alertdialog"]'));
    expect(button()?.disabled).toBe(true);

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    button()?.click();
    await waitFor(() => button()?.disabled === false, "arming");
    expect(patches).toEqual([]);
    expect(host.querySelector('[role="alertdialog"]')).not.toBeNull();

    button()?.click();
    await waitFor(() => !host.querySelector('[role="alertdialog"]'), "the dismissal");
    expect(patches).toEqual([{ path: "/api/attention/a1", body: { status: "dismissed" } }]);
  });

  it("waits again when what the alert says changes", async () => {
    pending = [MERGE];
    const host = await mount(200);
    const gotIt = () =>
      [...host.querySelectorAll("button")].find((b) => b.textContent === "Got it");
    await waitFor(() => gotIt()?.disabled === false, "arming");

    const { headsDownMerge } = MERGE.payload as { headsDownMerge: Record<string, unknown> };
    pushItem({
      ...MERGE,
      payload: { headsDownMerge: { ...headsDownMerge, why: "It fixes the outage." } },
    });
    await waitFor(() => host.textContent?.includes("It fixes the outage.") ?? false, "the change");
    expect(gotIt()?.disabled).toBe(true);
    await waitFor(() => gotIt()?.disabled === false, "arming again");
  });

  it("opens the PR the merge is for", async () => {
    pending = [MERGE];
    const host = await mount();

    const open = [...host.querySelectorAll("button")].find((b) => b.textContent === "Open PR");
    open?.click();

    expect(opened.map((item) => item.id)).toEqual(["a1"]);
  });

  it("shows the next merge once the first is dismissed", async () => {
    pending = [MERGE, UNANNOUNCED];
    const host = await mount();
    expect(host.textContent).toContain("1 more alert to look at.");

    [...host.querySelectorAll("button")].find((b) => b.textContent === "Got it")?.click();
    await new Promise((resolve) => setTimeout(resolve, 50));

    const dialog = host.querySelector('[role="alertdialog"]');
    expect(dialog?.textContent).toContain("#9");
    expect(dialog?.textContent).toContain("Risk not assessed");
    expect(dialog?.textContent).toContain("Open Heads down");
    expect(dialog?.textContent).not.toContain("more alert");
  });

  it("counts every other alert waiting, merges and instructions alike", async () => {
    pending = [MERGE, UNANNOUNCED, INSTRUCTION];
    const host = await mount();
    expect(host.textContent).toContain("2 more alerts to look at.");
  });

  it("ignores a merge payload that didn't come from heads-down mode", async () => {
    pending = [{ ...MERGE, source: "claude-hook" }];
    const host = await mount();
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("shows nothing when no merge is waiting", async () => {
    pending = [OTHER];
    const host = await mount();
    expect(host.querySelector('[role="alertdialog"]')).toBeNull();
  });
});

describe("MergeAlert with a merge held for review feedback", () => {
  const button = (host: HTMLElement, text: string) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent === text);

  it("shows the feedback ahead of merge announcements", async () => {
    pending = [MERGE, HELD];
    const host = await mount();

    const dialog = host.querySelector('[role="alertdialog"]');
    expect(dialog?.textContent).toContain("Heads down wants to merge a PR with open feedback");
    expect(dialog?.textContent).toContain("acme/billing#12");
    expect(dialog?.textContent).toContain("This drops the retry.");
    expect(dialog?.textContent).toContain("src/billing.ts:10");
    expect(dialog?.textContent).toContain("Changes requested by sam");
    expect(dialog?.textContent).toContain("Its workspace was asked to address this");
    expect(dialog?.textContent).not.toContain("Heads down is merging a PR");
  });

  it("says when the PR couldn't be checked, without claiming feedback", async () => {
    pending = [
      {
        ...HELD,
        payload: { headsDownMergeReview: { questionId: "q9", unchecked: "no token", prs: [] } },
      },
    ];
    const host = await mount();
    const dialog = host.querySelector('[role="alertdialog"]');
    expect(dialog?.textContent).toContain("couldn't check for feedback");
    expect(dialog?.textContent).toContain("no token");
    expect(dialog?.textContent).not.toContain("with open feedback");
  });

  const dialogText = (host: HTMLElement) =>
    host.querySelector('[role="alertdialog"]')?.textContent ?? "";

  const UNCHECKED: AttentionItem = {
    ...HELD,
    body: "Merge this PR? Heads down couldn't check it for open review feedback.",
    payload: { headsDownMergeReview: { questionId: "q9", unchecked: "no token", prs: [] } },
  };

  it("shows the question, the tool and its arguments when it couldn't check the PR", async () => {
    pending = [UNCHECKED];
    openQuestions = [
      {
        id: "q9",
        action: "mcp:github:merge_pull_request",
        toolArgs: { repo: "billing", pull_number: 12 },
      },
    ];
    const host = await mount();
    await waitFor(() => dialogText(host).includes("pull_number"), "the arguments");

    expect(dialogText(host)).toContain("Merge this PR?");
    expect(dialogText(host)).toContain("It would call mcp:github:merge_pull_request with:");
    expect(dialogText(host)).toContain('"pull_number": 12');
    expect(button(host, "Approve merge")?.disabled).toBe(false);
  });

  it("says so when the call has no arguments, and can still approve it", async () => {
    pending = [UNCHECKED];
    openQuestions = [{ id: "q9", action: "mcp:ci:merge", toolArgs: null }];
    const host = await mount();
    await waitFor(
      () => dialogText(host).includes("It would call mcp:ci:merge with no arguments."),
      "the call",
    );
    expect(button(host, "Approve merge")?.disabled).toBe(false);
  });

  it("can't approve a call that doesn't name its tool, and says why", async () => {
    pending = [UNCHECKED];
    openQuestions = [{ id: "q9", action: null, toolArgs: null }];
    const host = await mount();
    await waitFor(() => dialogText(host).includes("doesn't say which tool"), "the reason");
    expect(button(host, "Approve merge")?.disabled).toBe(true);
  });

  it("can't approve a merge it couldn't name until the call has loaded", async () => {
    pending = [UNCHECKED];
    const host = await mount();
    await waitFor(() => dialogText(host).includes("Couldn't load the call"), "the error");

    expect(button(host, "Approve merge")?.disabled).toBe(true);
    expect(button(host, "Review, don't merge")?.disabled).toBe(false);
  });

  it("waits again when the call loads, after a failed first try", async () => {
    pending = [UNCHECKED];
    const host = await mount(200);
    const review = () => button(host, "Review, don't merge");
    await waitFor(() => dialogText(host).includes("Couldn't load the call"), "the error");
    await waitFor(() => review()?.disabled === false, "arming");

    openQuestions = [{ id: "q9", action: "mcp:ci:merge", toolArgs: null }];
    await waitFor(() => dialogText(host).includes("It would call"), "the retry", 5_000);
    expect(review()?.disabled).toBe(true);
    expect(button(host, "Approve merge")?.disabled).toBe(true);
    await waitFor(() => button(host, "Approve merge")?.disabled === false, "arming again");
  }, 10_000);

  it("waits again when what the question shows changes", async () => {
    pending = [HELD];
    const host = await mount(200);
    await waitFor(() => button(host, "Approve merge")?.disabled === false, "arming");

    pushItem(held(HELD.id, { title: "Bill yearly" }, { questionId: "q9" }));
    await waitFor(() => dialogText(host).includes("Bill yearly"), "the new feedback");
    expect(button(host, "Approve merge")?.disabled).toBe(true);
    await waitFor(() => button(host, "Approve merge")?.disabled === false, "arming again");
  });

  it("approves the merge", async () => {
    pending = [HELD];
    const host = await mount();
    button(host, "Approve merge")?.click();
    await waitFor(() => posts.length === 1, "the answer");

    expect(posts).toEqual([
      { path: "/api/heads-down/questions/q9/answer", body: { choice: "approve" } },
    ]);
    expect(navigated).toEqual([]);
  });

  it("denies it and opens the PR to review, leaving the item settled by the answer", async () => {
    pending = [HELD];
    const host = await mount();
    expect(host.textContent).toContain(
      "The decision model would leave this to you: merging can't be undone",
    );
    button(host, "Review, don't merge")?.click();
    await waitFor(() => navigated.length === 1, "the PR to open");

    expect(posts).toEqual([
      { path: "/api/heads-down/questions/q9/answer", body: { choice: "deny" } },
    ]);
    expect(navigated).toEqual([{ type: "pr", owner: "acme", repo: "billing", number: 12 }]);
    // Marking it read would undo the resolve the answer made.
    expect(patches).toEqual([]);
    expect(opened).toEqual([]);
  });

  it("passes the user's directions on with a denial", async () => {
    pending = [HELD];
    const host = await mount();
    expect(directionsBox(host).disabled).toBe(false);
    typeInto(directionsBox(host), "  Ask sam whether the retry matters first  ");
    button(host, "Review, don't merge")?.click();
    await waitFor(() => posts.length === 1, "the answer");

    expect(posts).toEqual([
      {
        path: "/api/heads-down/questions/q9/answer",
        body: { choice: "deny", answer: "Ask sam whether the retry matters first" },
      },
    ]);
  });

  it("shows a held instruction as one, with the text it would send", async () => {
    const instruction = "Address the review comments, then merge PR #12.";
    pending = [held("q10", {}, { action: "send_workspace_instruction", instruction })];
    const host = await mount();

    expect(dialogText(host)).toContain(
      "wants to send an instruction that mentions merging a PR with open feedback",
    );
    expect(dialogText(host)).toContain(instruction);
    expect(button(host, "Approve merge")).toBeUndefined();
    button(host, "Approve sending it")?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]?.body).toEqual({ choice: "approve" });
  });

  it("says when it couldn't check the PR a held instruction mentions", async () => {
    pending = [held("q11", {}, { unchecked: "no token", prs: [], instruction: "Merge PR #12." })];
    const host = await mount();
    expect(dialogText(host)).toContain(
      "wants to send an instruction that mentions merging a PR it couldn't check for feedback",
    );
    expect(dialogText(host)).toContain("Merge PR #12.");
  });

  it("sends a plain denial when the directions are only spaces", async () => {
    pending = [HELD];
    const host = await mount();
    typeInto(directionsBox(host), "   ");
    button(host, "Review, don't merge")?.click();
    await waitFor(() => posts.length === 1, "the answer");
    expect(posts[0]?.body).toEqual({ choice: "deny" });
  });

  it("can't be answered by a click that lands as it appears", async () => {
    pending = [HELD];
    // Never arms during the test, so how long mounting takes doesn't matter.
    const host = await mount(60_000);
    expect(button(host, "Approve merge")?.disabled).toBe(true);
    expect(button(host, "Review, don't merge")?.disabled).toBe(true);
    expect(button(host, "Later")?.disabled).toBe(true);
    button(host, "Approve merge")?.click();
    button(host, "Review, don't merge")?.click();
    expect(posts).toEqual([]);
  });

  it("isn't put away by an Escape that lands before it arms", async () => {
    pending = [MERGE, HELD];
    const host = await mount(1_000);
    const approve = () => button(host, "Approve merge");
    await waitFor(() => approve() !== undefined, "the question");
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await waitFor(() => approve()?.disabled === false, "arming");
    expect(dialogText(host)).toContain("with open feedback");

    // The key listener is swapped in an effect, just after the buttons enable.
    await waitFor(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
      return dialogText(host).includes("Heads down is merging a PR");
    }, "the alert");
  });

  it("arms after a moment, with focus on the dialog rather than a button", async () => {
    pending = [HELD];
    const host = await mount(50);
    await waitFor(() => button(host, "Approve merge")?.disabled === false, "the buttons to arm");
    expect(document.activeElement?.getAttribute("role")).toBe("alertdialog");
    button(host, "Approve merge")?.click();
    await waitFor(() => posts.length === 1, "the answer");
  });

  it("goes to the Heads down page on Review when there's no PR to open", async () => {
    pending = [held("q18", {}, { unchecked: "no token", prs: [] })];
    const host = await mount();
    button(host, "Review, don't merge")?.click();
    await waitFor(() => navigated.length === 1, "the page to open");
    expect(posts).toEqual([
      { path: "/api/heads-down/questions/q18/answer", body: { choice: "deny" } },
    ]);
    expect(navigated).toEqual([{ type: "heads-down" }]);
  });

  const failWith = (status: number, error: string) => () =>
    new Response(JSON.stringify({ error }), {
      status,
      headers: { "content-type": "application/json" },
    });

  it("closes, and clears the item, when the question was no longer open", async () => {
    answerResponse = failWith(409, "no open question with that id");
    pending = [HELD];
    const host = await mount();
    button(host, "Approve merge")?.click();
    await waitFor(() => dialogText(host).includes("isn't waiting on you any more"), "the reason");

    expect(dialogText(host)).toContain("this answer wasn't used");
    expect(dialogText(host)).not.toContain("409");
    expect(button(host, "Approve merge")).toBeUndefined();
    expect(button(host, "Review, don't merge")).toBeUndefined();
    expect(host.querySelector("textarea")?.disabled).toBe(true);
    button(host, "Close")?.click();
    await waitFor(() => !host.querySelector('[role="alertdialog"]'), "the dialog to close");
    expect(patches).toEqual([{ path: "/api/attention/a4", body: { status: "dismissed" } }]);
  });

  it("waits again before Close works, so input meant for Approve can't clear the item", async () => {
    answerResponse = failWith(409, "no open question with that id");
    pending = [HELD];
    const host = await mount(1_000);
    await waitFor(() => button(host, "Approve merge")?.disabled === false, "it to arm");
    button(host, "Approve merge")?.click();
    await waitFor(() => button(host, "Close") !== undefined, "the close button");

    expect(button(host, "Close")?.disabled).toBe(true);
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(patches).toEqual([]);
    await waitFor(() => button(host, "Close")?.disabled === false, "it to arm again");
  });

  it("offers only to close a call that is no longer waiting, and Escape clears it too", async () => {
    pending = [UNCHECKED];
    openQuestions = [{ id: "another", action: "mcp:ci:merge", toolArgs: null }];
    const host = await mount();
    await waitFor(() => button(host, "Close") !== undefined, "the close button");
    expect(dialogText(host)).toContain("isn't waiting on you any more");
    expect(dialogText(host)).not.toContain("this answer wasn't used");
    expect(button(host, "Review, don't merge")).toBeUndefined();

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await waitFor(() => !host.querySelector('[role="alertdialog"]'), "the dialog to close");
    expect(patches).toEqual([{ path: "/api/attention/a4", body: { status: "dismissed" } }]);
    expect(posts).toEqual([]);
  });

  it("puts it away on Later without answering", async () => {
    pending = [HELD];
    const host = await mount();
    button(host, "Later")?.click();
    await waitFor(() => !host.querySelector('[role="alertdialog"]'), "the dialog to close");
    expect(posts).toEqual([]);
    expect(patches).toEqual([]);
  });

  it("shows why an answer failed and lets the user try again", async () => {
    answerResponse = failWith(500, "the database is down");
    pending = [HELD];
    const host = await mount();
    button(host, "Approve merge")?.click();
    await waitFor(() => dialogText(host).includes("the database is down"), "the error");

    expect(button(host, "Approve merge")?.disabled).toBe(false);
    expect(button(host, "Review, don't merge")?.disabled).toBe(false);
    expect(navigated).toEqual([]);
  });

  it("puts it away on Escape without answering, and shows the next alert", async () => {
    pending = [MERGE, HELD];
    const host = await mount();
    let reachedBelow = false;
    const below = (e: KeyboardEvent) => {
      if (e.key === "Escape") reachedBelow = true;
    };
    window.addEventListener("keydown", below);
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
    expect(dialogText(host)).toContain("with open feedback");
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    window.removeEventListener("keydown", below);
    await waitFor(() => dialogText(host).includes("Heads down is merging a PR"), "the alert");

    expect(reachedBelow).toBe(false);
    expect(posts).toEqual([]);
    expect(patches).toEqual([]);
  });

  it("puts away one held merge and shows the next", async () => {
    pending = [HELD, held("q10", { repo: "acme/web", number: 3 })];
    const host = await mount();
    expect(dialogText(host)).toContain("acme/billing#12");
    expect(dialogText(host)).toContain("1 more merge waiting on you.");

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await waitFor(() => dialogText(host).includes("acme/web#3"), "the next held merge");
    expect(dialogText(host)).not.toContain("more merge");
  });

  it("says whether anyone was asked to address the feedback", async () => {
    const cases: [HeldPr, string][] = [
      [{ workspaceId: null, handedOff: false }, "No workspace has this PR"],
      [{ handedOff: false }, "Its workspace couldn't be asked"],
      [{ handedOff: false, fromOutsiders: true }, "may be from people outside the repo"],
    ];
    for (const [pr, text] of cases) {
      pending = [held("q11", pr)];
      const host = await mount();
      expect(dialogText(host)).toContain(text);
      for (const unmount of mounted.splice(0)) unmount();
    }
  });

  it("says when there are more threads than it shows", async () => {
    pending = [held("q12", { threadCount: 3, changesRequestedBy: [] })];
    let host = await mount();
    expect(dialogText(host)).toContain("2 more unresolved threads on the PR.");
    expect(dialogText(host)).not.toContain("Changes requested");
    for (const unmount of mounted.splice(0)) unmount();

    pending = [held("q13", { threadsTruncated: true })];
    host = await mount();
    expect(dialogText(host)).toContain("may have more threads that couldn't be loaded");
  });

  it("ignores a held merge that didn't come from heads-down mode, or isn't well-formed", async () => {
    const bad: AttentionItem[] = [
      { ...HELD, source: "claude-hook" },
      { ...HELD, kind: "info" },
      { ...HELD, sessionKey: "ws:1" },
      held("q14", {}, { questionId: 9 }),
      held("q15", {}, { prs: "acme/billing#12" }),
      held("q16", { threads: undefined }),
      held("q17", { changesRequestedBy: undefined }),
      held("q19", { number: "12" }),
    ];
    for (const item of bad) {
      pending = [item];
      const host = await mount();
      expect(host.querySelector('[role="alertdialog"]')).toBeNull();
      for (const unmount of mounted.splice(0)) unmount();
    }
  });
});

afterAll(resetSidecarApi);
