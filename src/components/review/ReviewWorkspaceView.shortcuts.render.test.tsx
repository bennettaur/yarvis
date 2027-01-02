import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { NewComment } from "../../lib/pr/types";
import { invalidate } from "../../lib/resourceCache";
import type { ReviewWorkspace, ReviewWorkspacePr } from "../../lib/reviewWorkspaces/api";
import type { ReviewDraft } from "../../lib/reviewWorkspaces/drafts";
import type { FeedbackInput } from "../../lib/reviewWorkspaces/feedback";
import type { VerificationChecklist } from "../../lib/reviewWorkspaces/verification";
import { resetPrApi, stubPrApi } from "../../test/prApi";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetReviewApi, stubReviewApi } from "../../test/reviewWorkspacesApi";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import ReviewWorkspaceView from "./ReviewWorkspaceView";

const HEAD = "h".repeat(40);
const pr = {
  id: "pr1",
  workspaceId: "ws",
  refKey: "gh:octo/repo/7",
  ref: { provider: "github", owner: "octo", repo: "repo", number: 7 },
  title: "Cache user lookups",
  colorIndex: 0,
  position: 0,
  status: "ready",
  worktreeStatus: "ready",
  headSha: HEAD,
  mergeBaseSha: "b".repeat(40),
  setupConsent: "declined",
  setupStatus: "skipped",
} as ReviewWorkspacePr;

const finding = (title: string, line: number) => ({
  title,
  detail: "Why.",
  severity: "medium" as const,
  path: "a.ts",
  line,
});
const checklist = {
  headSha: HEAD,
  themes: [],
  items: [
    {
      section: "tests",
      theme: "correctness",
      label: "Test quality",
      latest: null,
      result: { id: "run-tests", current: true },
    },
  ],
  report: {
    mustRead: [],
    tests: { status: "issues", findings: [finding("First gap", 1), finding("Second gap", 2)] },
  },
  defaultSections: [],
  namedTickets: [],
  size: null,
} as unknown as VerificationChecklist;

const draft = {
  id: "d1",
  source: "verification",
  sourceKey: "tests:a.ts:t",
  label: "Test quality",
  path: "b.ts",
  line: 3,
  headSha: HEAD,
  title: "Gap",
  body: "Gap",
  editedBody: null,
  status: "open",
  outcome: null,
  stale: false,
} as ReviewDraft;

const accepted = { ...draft, id: "d2", line: 4, status: "accepted" } as ReviewDraft;

let feedback: FeedbackInput[];
let posted: unknown[];
let viewed: string[];
let viewedLoaded: Promise<void>;
let unmount = () => {};
let host: HTMLElement;

beforeEach(() => {
  localStorage.clear();
  feedback = [];
  posted = [];
  viewed = [];
  viewedLoaded = Promise.resolve();
  stubPrApi({
    postPrComment: async (_ref: unknown, comment: NewComment) => {
      posted.push(comment);
      return {} as never;
    },
    applyReviewAction: async (...args: unknown[]) => {
      posted.push(args);
      return undefined as never;
    },
  });
  stubReviewApi({
    getReviewWorkspace: async () =>
      ({ id: "ws", name: "Cache review", status: "active", prs: [pr] }) as ReviewWorkspace,
    reviewChangedFiles: async () => ({
      headSha: HEAD,
      mergeBaseSha: "b".repeat(40),
      files: ["a.ts", "b.ts"].map((path) => ({
        path,
        status: "modified" as const,
        additions: 1,
        deletions: 0,
        // Binary, so the diff tab stops short of loading Monaco.
        binary: true,
      })),
    }),
    reviewTree: async () => ({ headSha: HEAD, paths: ["a.ts", "b.ts"] }),
    verificationChecklist: async () => checklist,
    verificationEvidence: async () => ({ headSha: HEAD, items: [], notes: [] }) as never,
    verificationUpstack: async () => ({ headSha: HEAD, layers: [], note: null }),
    verificationFeedback: async () => [],
    getMutationTesting: async () => ({ run: null, headSha: HEAD, blocked: null, sandboxNotes: "" }),
    saveVerificationFeedback: async (_ws, _pr, input) => {
      feedback.push(input);
      return { id: "f1", ...input, actions: [], updatedAt: "" } as never;
    },
  });
  stubSidecarApi({
    sidecarFetch: async (url: string, init?: RequestInit) => {
      const reply = (value: unknown) => new Response(JSON.stringify(value));
      if (url.endsWith("/viewed")) {
        await viewedLoaded;
        if (init?.method === "POST") viewed.push(JSON.parse(String(init.body)).path);
        return reply(viewed);
      }
      if (url.endsWith("/drafts")) return reply({ headSha: HEAD, drafts: [draft, accepted] });
      return new Response("{}", { status: 503 });
    },
  });
});

afterEach(() => {
  unmount();
  resetReviewApi();
});
afterAll(() => {
  resetPrApi();
  resetSidecarApi();
});

async function mount(focusTab: "verification" | "description" = "verification") {
  const mounted = await mountForInteraction(
    createElement(ReviewWorkspaceView, {
      workspaceId: "ws",
      focusPrId: "pr1",
      focusTab,
      onFocusHandled: () => {},
      onBack: () => {},
      onArchived: () => {},
    }),
  );
  host = mounted.host;
  unmount = mounted.unmount;
  await waitFor(() => host.textContent?.includes("b.ts") === true, "the changed files");
  if (focusTab === "verification") {
    await waitFor(() => host.textContent?.includes("Second gap") === true, "the report");
  }
}

const press = (letter: string, init: KeyboardEventInit = {}) =>
  (document.activeElement ?? document.body).dispatchEvent(
    new KeyboardEvent("keydown", {
      code: `Key${letter}`,
      altKey: true,
      bubbles: true,
      cancelable: true,
      ...init,
    }),
  );
const focusedText = () => document.activeElement?.parentElement?.textContent ?? "";
const viewControl = () =>
  host.querySelector<HTMLButtonElement | HTMLInputElement>(
    '[role="tabpanel"]:not(.hidden) [data-review-control="viewed-next"]',
  );
const activeTabTitle = () => host.querySelector('[role="tab"][aria-selected="true"]')?.textContent;

describe("the archive prompt", () => {
  it("returns focus to the Archive button on Cancel", async () => {
    await mount("description");
    const button = (label: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.trim() === label);
    const archive = button("Archive") as HTMLButtonElement;
    archive.click();
    await waitFor(() => document.activeElement === button("Cancel"), "Cancel to take focus");
    button("Cancel")?.click();
    await waitFor(() => document.activeElement === archive, "focus on Archive");
  });
});

describe("review shortcuts on the report", () => {
  it("step through the findings and answer the focused one, posting nothing", async () => {
    await mount();
    press("A");
    expect(feedback).toEqual([]);

    press("N");
    expect(focusedText()).toContain("First gap");
    press("N");
    expect(focusedText()).toContain("Second gap");
    press("P");
    press("A");
    await waitFor(() => feedback.length === 1, "the answer");
    expect(feedback[0]).toMatchObject({ verdict: "accepted", item: { title: "First gap" } });
    expect(posted).toEqual([]);
  });

  it("goes on from where a finding was once it has left the list", async () => {
    invalidate("");
    const findings = [finding("First gap", 1), finding("Second gap", 2), finding("Third gap", 3)];
    stubReviewApi({
      verificationChecklist: async () => ({
        ...checklist,
        report: { mustRead: [], tests: { status: "issues", findings } },
      }),
    });
    await mount();
    press("N");
    press("N");
    expect(focusedText()).toContain("Second gap");
    (document.activeElement as HTMLElement).closest("li")?.remove();
    press("N");
    expect(focusedText()).toContain("Third gap");
    invalidate("");
  });

  it("asks why on a drop, and leaves the keys to the box while typing", async () => {
    await mount();
    press("N");
    press("X");
    await waitFor(() => document.activeElement?.tagName === "TEXTAREA", "the reason box");
    expect(press("A")).toBe(true);
    expect(press("N")).toBe(true);
    expect(document.activeElement?.tagName).toBe("TEXTAREA");
    expect(feedback).toEqual([]);
  });

  it("opens the rating form on R", async () => {
    await mount();
    press("N");
    press("R");
    await waitFor(
      () => /^(TEXTAREA|SELECT|INPUT)$/.test(document.activeElement?.tagName ?? ""),
      "the rating form",
    );
    expect(feedback).toEqual([]);
  });

  it("do nothing under a dialog, or for a held key", async () => {
    await mount();
    press("N");
    expect(focusedText()).toContain("First gap");
    press("A", { repeat: true });
    const dialog = document.body.appendChild(document.createElement("div"));
    dialog.setAttribute("aria-modal", "true");
    press("A");
    dialog.remove();
    press("A");
    await waitFor(() => feedback.length > 0, "the answer");
    expect(feedback).toHaveLength(1);
  });

  it("stop once the user clicks outside the workspace", async () => {
    await mount();
    document.body.dispatchEvent(new Event("pointerdown", { bubbles: true }));
    press("N");
    expect(document.activeElement).toBe(document.body);
  });
});

describe("review shortcuts elsewhere", () => {
  it("open the Decision and focus it", async () => {
    await mount("description");
    press("O");
    await waitFor(
      () => document.activeElement?.hasAttribute("data-review-decision") === true,
      "the Decision",
    );
    expect(activeTabTitle()).toContain("Verification");
    expect(posted).toEqual([]);
  });

  it("open the file of the next draft", async () => {
    await mount("description");
    press("N");
    await waitFor(() => activeTabTitle()?.includes("b.ts") === true, "the draft's file");
  });

  it("wait for the viewed list rather than going on without marking the file", async () => {
    let load = () => {};
    viewedLoaded = new Promise((resolve) => {
      load = resolve;
    });
    await mount("description");
    [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("a.ts"))?.click();
    await waitFor(() => host.textContent?.includes("Viewed, next") === true, "the first diff");
    press("V");
    expect(activeTabTitle()).toContain("a.ts");
    load();
    await waitFor(() => viewControl()?.disabled === false, "the viewed list");
    press("V");
    await waitFor(() => viewed.length === 1, "the file to be marked");
  });

  it("mark the file viewed and go on, the last file too", async () => {
    await mount("description");
    [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("a.ts"))?.click();
    await waitFor(() => viewControl()?.disabled === false, "the first diff");
    press("V");
    await waitFor(() => activeTabTitle()?.includes("b.ts") === true, "the next file");
    await waitFor(() => viewControl()?.disabled === false, "the last file's checkbox");
    press("V");
    await waitFor(() => viewed.length === 2, "both files to be marked");
    expect(viewed).toEqual(["a.ts", "b.ts"]);
  });
});

it("gives no shortcut a control that posts", async () => {
  await mount();
  const labels = [...host.querySelectorAll("[data-review-control]")].map((b) => b.textContent);
  expect(new Set(labels)).toEqual(new Set(["Agree", "Reject…", "Change rating…"]));

  [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("b.ts"))?.click();
  const post = () =>
    [...host.querySelectorAll("button")].find((b) => /^Post /.test(b.textContent ?? ""));
  await waitFor(() => post() !== undefined, "the button that posts drafts");
  expect(post()?.hasAttribute("data-review-control")).toBe(false);
});
